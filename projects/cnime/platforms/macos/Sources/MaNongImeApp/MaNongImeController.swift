import AppKit
import Carbon
import CnimeMacosFfi
import InputMethodKit
import MaNongImeShared
import MaNongImeUI

@objc(MaNongImeController)
public final class MaNongImeController: IMKInputController {
    private var session: MacImeSession?
    private var lastShiftDown = false
    private var hasMarkedText = false
    /// Last caret rectangle this client reported. Used when a later query returns nothing
    /// (some Electron/web views do so mid-composition) instead of jumping to the mouse pointer.
    private var lastCaretRect: NSRect?

    /// Key handling slower than this is logged at notice level (always at debug level).
    private static let slowKeyThresholdMs: Double = 30

    /// A next-word suggestion closes by itself after this long without a key press.
    private static let nextWordIdleTimeout: TimeInterval = 3
    private var nextWordTimer: Timer?

    deinit {
        nextWordTimer?.invalidate()
    }

    private func ensureSession() -> MacImeSession? {
        if let existing = session {
            return existing
        }
        guard let eng = AppDelegate.shared?.engine else {
            return nil
        }
        let s = eng.newSession()
        session = s
        return s
    }

    private func activeClient(sender: Any? = nil) -> (any IMKTextInput)? {
        (sender as? any IMKTextInput) ?? (self.client() as? any IMKTextInput)
    }

    public override func recognizedEvents(_ sender: Any!) -> Int {
        Int(NSEvent.EventTypeMask([.keyDown, .flagsChanged]).rawValue)
    }

    public override func activateServer(_ sender: Any!) {
        super.activateServer(sender)
        cancelNextWordTimer()
        lastShiftDown = false
        hasMarkedText = false
        lastCaretRect = nil
        let client = activeClient(sender: sender)
        AppDelegate.shared?.activeController = self
        let secureNow = AppDelegate.shared?.observeSecureEventInputNow() ?? IsSecureEventInputEnabled()

        if let s = ensureSession() {
            s.reloadConfig()
            if let frontID = (client?.bundleIdentifier()).flatMap({ $0.isEmpty ? nil : $0 })
                ?? NSWorkspace.shared.frontmostApplication?.bundleIdentifier {
                _ = s.activateApp(bundleId: frontID, systemDark: isSystemDarkAppearance())
            }
            if secureNow {
                s.updateContext(leftContext: "", rightContext: "")
            } else {
                refreshLeftContext(client: client, session: s)
            }
        }
        AppDelegate.shared?.refreshStatusBar()
    }

    public override func deactivateServer(_ sender: Any!) {
        cancelNextWordTimer()
        AppDelegate.shared?.observeSecureEventInputNow()
        commitComposition(sender)
        AppDelegate.shared?.flushTypingSpeedIfDue()
        lastShiftDown = false
        hasMarkedText = false
        lastCaretRect = nil
        if AppDelegate.shared?.activeController === self {
            AppDelegate.shared?.candidatePanel?.hide()
            AppDelegate.shared?.statusBarPanel?.hide()
            AppDelegate.shared?.activeController = nil
        }
        super.deactivateServer(sender)
    }

    public override func commitComposition(_ sender: Any!) {
        cancelNextWordTimer()
        guard let s = ensureSession() else { return }
        let client = activeClient(sender: sender)
        let vm = s.candidateViewModel()
        // A next-word suggestion's preedit is the "联想 · Tab" hint, not typed text: never insert it.
        if !vm.preeditDisplay.isEmpty && !vm.nextWordActive {
            client?.insertText(vm.preeditDisplay, replacementRange: NSRange(location: NSNotFound, length: 0))
            hasMarkedText = false
        } else if hasMarkedText {
            client?.setMarkedText(
                "",
                selectionRange: NSRange(location: 0, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            hasMarkedText = false
        }
        s.cancelComposition()
        lastCaretRect = nil
        AppDelegate.shared?.candidatePanel?.hide()
    }

    public override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        guard let event = event else { return false }
        let client = activeClient(sender: sender)

        // Synchronously push macOS SecureEventInput state to the engine before handling any key,
        // and pass keys untouched while password/terminal secure prompt is active.
        let secureNow = AppDelegate.shared?.observeSecureEventInputNow() ?? IsSecureEventInputEnabled()
        if secureNow {
            Log.input.debug("secure event input on: passing keys through")
            cancelNextWordTimer()
            if hasMarkedText {
                client?.setMarkedText(
                    "",
                    selectionRange: NSRange(location: 0, length: 0),
                    replacementRange: NSRange(location: NSNotFound, length: 0)
                )
                hasMarkedText = false
            }
            session?.cancelShiftTap()
            session?.cancelComposition()
            session?.clearLastCommitSnapshot()
            lastShiftDown = false
            lastCaretRect = nil
            AppDelegate.shared?.candidatePanel?.hide()
            return false
        }

        guard let s = ensureSession() else { return false }

        if event.type == .flagsChanged {
            let flags = event.modifierFlags
            let shiftNow = flags.contains(.shift)
            let others = !flags.intersection([.control, .option, .command]).isEmpty
            if shiftNow == lastShiftDown && !others {
                return false
            }
            lastShiftDown = shiftNow
            // Left Shift keyCode = 56, Right Shift keyCode = 60 on macOS
            let isRight = event.keyCode == 60
            let outcome = s.onShiftFlags(shiftDown: shiftNow, otherModifiers: others, isRight: isRight)
            applyOutcome(outcome, client: client, session: s)
            if outcome.chineseModeToggled || outcome.statusChanged {
                AppDelegate.shared?.refreshStatusBar()
            }
            if outcome.configPersisted {
                ControlClient.notifyHostConfigChanged()
            }
            return outcome.handled
        }

        guard event.type == .keyDown else { return false }

        let flags = event.modifierFlags
        guard let keyEvent = mapKeyEvent(event, flags: flags) else {
            s.cancelShiftTap()
            dismissNextWordSuggestions()
            return false
        }

        let isReconvertShortcut = keyEvent.kind == .char
            && keyEvent.control
            && keyEvent.shift
            && !keyEvent.option
            && !keyEvent.command
            && (keyEvent.character == "r" || keyEvent.character == "R")

        var verifiedDeleteRange: NSRange? = nil
        let started = DispatchTime.now().uptimeNanoseconds
        let outcome: MacKeyOutcome
        if isReconvertShortcut {
            guard let preview = s.peekReconvertLastCommit(),
                  preview.deleteUtf16Len > 0,
                  let client = client else {
                return false
            }
            let deleteLen = Int(preview.deleteUtf16Len)
            let sel = client.selectedRange()
            guard sel.location != NSNotFound,
                  sel.length == 0,
                  sel.location >= deleteLen else {
                return false
            }
            let deleteRange = NSRange(location: sel.location - deleteLen, length: deleteLen)
            guard client.attributedSubstring(from: deleteRange)?.string == preview.committedText else {
                return false
            }
            cancelNextWordTimer()
            s.cancelShiftTap()
            verifiedDeleteRange = deleteRange
            outcome = s.reconvertLastCommit()
        } else {
            cancelNextWordTimer()
            outcome = s.handleKeyEvent(event: keyEvent)
        }
        let engineMs = Log.elapsedMs(since: started)
        applyOutcome(outcome, client: client, session: s, verifiedDeleteRange: verifiedDeleteRange)
        let totalMs = Log.elapsedMs(since: started)
        // Timings and the key's kind only: never the character or any text.
        if totalMs >= Self.slowKeyThresholdMs {
            Log.input.notice(
                "slow key: engine \(engineMs, format: .fixed(precision: 1), privacy: .public) ms, total \(totalMs, format: .fixed(precision: 1), privacy: .public) ms, kind \(String(describing: keyEvent.kind), privacy: .public), app \(NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? "?", privacy: .public)"
            )
        } else {
            Log.input.debug(
                "key: engine \(engineMs, format: .fixed(precision: 1), privacy: .public) ms, total \(totalMs, format: .fixed(precision: 1), privacy: .public) ms"
            )
        }
        if outcome.chineseModeToggled || outcome.statusChanged {
            AppDelegate.shared?.refreshStatusBar()
        }
        if outcome.configPersisted {
            ControlClient.notifyHostConfigChanged()
        }
        return outcome.handled
    }

    public override func menu() -> NSMenu! {
        let menu = NSMenu()
        let settingsItem = NSMenuItem(title: "打开码农输入法设置...", action: #selector(openSettingsMenuAction), keyEquivalent: "")
        settingsItem.target = self
        menu.addItem(settingsItem)
        return menu
    }

    @objc private func openSettingsMenuAction() {
        AppDelegate.shared?.openSettingsApp()
    }

    public func commitCandidateFromMouse(indexInPage: UInt32) {
        guard let s = ensureSession() else { return }
        let outcome = s.selectCandidate(indexInPage: indexInPage)
        applyOutcome(outcome, client: activeClient(), session: s)
    }

    public func turnPageFromMouse(delta: Int32) {
        guard let s = ensureSession() else { return }
        if s.turnPage(delta: delta) {
            updateCandidateOverlay(client: activeClient(), session: s)
        }
    }

    public func notifyFrontAppChanged(bundleId: String) {
        _ = bundleId
        cancelNextWordTimer()
        session?.cancelShiftTap()
        lastShiftDown = false
        lastCaretRect = nil
        AppDelegate.shared?.candidatePanel?.hide()
    }

    public func reloadEnginePreferences() {
        session?.reloadConfig()
    }

    public func syncStatusFieldFromHost(field: String, value: Bool) {
        guard let s = session else { return }
        s.applyStatusFieldSync(field: field, value: value)
        let client = activeClient()
        let vm = s.candidateViewModel()
        if vm.visible {
            if !vm.nextWordActive && hasMarkedText {
                let nsPre = vm.preeditDisplay as NSString
                client?.setMarkedText(
                    vm.preeditDisplay,
                    selectionRange: NSRange(location: nsPre.length, length: 0),
                    replacementRange: NSRange(location: NSNotFound, length: 0)
                )
            }
            updateCandidateOverlay(client: client, session: s)
        } else {
            if hasMarkedText {
                client?.setMarkedText(
                    "",
                    selectionRange: NSRange(location: 0, length: 0),
                    replacementRange: NSRange(location: NSNotFound, length: 0)
                )
                hasMarkedText = false
            }
            cancelNextWordTimer()
            lastCaretRect = nil
            AppDelegate.shared?.candidatePanel?.hide()
        }
    }

    public func currentStatusSnapshot(systemDark: Bool) -> MacStatusBarSnapshot? {
        session?.statusBarSnapshot(systemDark: systemDark)
    }

    private func applyOutcome(
        _ outcome: MacKeyOutcome,
        client: (any IMKTextInput)?,
        session: MacImeSession,
        verifiedDeleteRange: NSRange? = nil
    ) {
        if outcome.deleteBackwardChars > 0 {
            let deleteCount = Int(outcome.deleteBackwardChars)
            if let deleteRange = verifiedDeleteRange, deleteRange.length == deleteCount {
                client?.insertText("", replacementRange: deleteRange)
                hasMarkedText = false
                refreshLeftContext(client: client, session: session)
            } else if let sel = client?.selectedRange(),
                      sel.location != NSNotFound,
                      sel.length == 0,
                      sel.location >= deleteCount {
                client?.insertText("", replacementRange: NSRange(location: sel.location - deleteCount, length: deleteCount))
                hasMarkedText = false
                refreshLeftContext(client: client, session: session)
            }
        }
        if let commit = outcome.commitText {
            client?.insertText(commit, replacementRange: NSRange(location: NSNotFound, length: 0))
            hasMarkedText = false
            refreshLeftContext(client: client, session: session)
            AppDelegate.shared?.refreshStatusBar()
        }
        if let preedit = outcome.preeditText {
            let nsPre = preedit as NSString
            client?.setMarkedText(
                preedit,
                selectionRange: NSRange(location: nsPre.length, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            hasMarkedText = true
        } else if outcome.handled && outcome.commitText == nil && hasMarkedText {
            client?.setMarkedText(
                "",
                selectionRange: NSRange(location: 0, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            hasMarkedText = false
        }

        if outcome.showCandidates {
            updateCandidateOverlay(client: client, session: session)
        } else {
            let vm = session.candidateViewModel()
            if vm.visible && (!outcome.handled || vm.nextWordActive) {
                updateCandidateOverlay(client: client, session: session)
            } else {
                cancelNextWordTimer()
                lastCaretRect = nil
                AppDelegate.shared?.candidatePanel?.hide()
            }
        }
    }

    private func updateCandidateOverlay(client: (any IMKTextInput)?, session: MacImeSession) {
        guard let app = AppDelegate.shared, let eng = app.engine else { return }
        let vm = session.candidateViewModel()
        let tokens = eng.skinTokens(systemDark: isSystemDarkAppearance())
        app.candidatePanel?.update(viewModel: vm, tokens: tokens, caretRect: resolveCaretRect(client: client))
        // Every path that puts a next-word suggestion on screen (a commit by key or by mouse)
        // passes here: start its idle timeout.
        if vm.visible && vm.nextWordActive {
            scheduleNextWordTimer()
        } else {
            cancelNextWordTimer()
        }
    }

    /// Cancels a pending Shift tap and closes leftover next-word suggestions when the user clicks elsewhere.
    func cancelPendingInteractionsOnClick() {
        lastShiftDown = false
        session?.cancelShiftTap()
        session?.clearLastCommitSnapshot()
        dismissNextWordSuggestions()
    }

    /// Closes a next-word suggestion left on screen: after a click elsewhere or a few idle
    /// seconds; the engine would otherwise keep it until the next key.
    func dismissNextWordSuggestions() {
        cancelNextWordTimer()
        guard let s = session else { return }
        let vm = s.candidateViewModel()
        if !vm.visible {
            lastCaretRect = nil
            AppDelegate.shared?.candidatePanel?.hide()
            return
        }
        guard vm.nextWordActive, vm.rawPinyin.isEmpty else { return }
        s.cancelComposition()
        lastCaretRect = nil
        AppDelegate.shared?.candidatePanel?.hide()
    }

    private func scheduleNextWordTimer() {
        cancelNextWordTimer()
        let timer = Timer(timeInterval: Self.nextWordIdleTimeout, repeats: false) { [weak self] _ in
            self?.dismissNextWordSuggestions()
        }
        RunLoop.main.add(timer, forMode: .common)
        nextWordTimer = timer
    }

    private func cancelNextWordTimer() {
        nextWordTimer?.invalidate()
        nextWordTimer = nil
    }

    private func resolveCaretRect(client: (any IMKTextInput)?) -> NSRect {
        if let rect = CaretLocator.caretRectIfAvailable(for: client) {
            lastCaretRect = rect
            return rect
        }
        let app = NSWorkspace.shared.frontmostApplication?.bundleIdentifier ?? "?"
        if let last = lastCaretRect {
            Log.ui.debug("no caret rect from \(app, privacy: .public): reusing the last one")
            return last
        }
        Log.ui.info("no caret rect from \(app, privacy: .public): placing candidates at the mouse pointer")
        return CaretLocator.mouseFallbackRect()
    }

    private func refreshLeftContext(client: (any IMKTextInput)?, session: MacImeSession) {
        guard let client = client else {
            session.updateContext(leftContext: "", rightContext: "")
            return
        }
        let sel = client.selectedRange()
        guard sel.location != NSNotFound, sel.location > 0 else {
            session.updateContext(leftContext: "", rightContext: "")
            return
        }
        let take = min(sel.location, 64)
        let range = NSRange(location: sel.location - take, length: take)
        if let attrStr = client.attributedSubstring(from: range) {
            var leftText = attrStr.string
            if let firstUnit = leftText.utf16.first, UTF16.isTrailSurrogate(firstUnit) {
                leftText = String(leftText.utf16.dropFirst()) ?? ""
            }
            session.updateContext(leftContext: leftText, rightContext: "")
        }
    }

    private func mapKeyEvent(_ event: NSEvent, flags: NSEvent.ModifierFlags) -> MacKeyEvent? {
        let shift = flags.contains(.shift)
        let control = flags.contains(.control)
        let option = flags.contains(.option)
        let command = flags.contains(.command)
        let chars = event.charactersIgnoringModifiers ?? ""

        let kind: MacKeyKind
        switch Int(event.keyCode) {
        case kVK_Space: kind = .space
        case kVK_Return, kVK_ANSI_KeypadEnter: kind = .`return`
        case kVK_Delete: kind = .backspace
        case kVK_Escape: kind = .escape
        case kVK_Tab: kind = .tab
        case kVK_UpArrow: kind = .up
        case kVK_DownArrow: kind = .down
        case kVK_LeftArrow: kind = .left
        case kVK_RightArrow: kind = .right
        case kVK_PageUp: kind = .pageUp
        case kVK_PageDown: kind = .pageDown
        default: kind = flags.contains(.numericPad) ? .keypadChar : .char
        }

        if kind == .char || kind == .keypadChar {
            // Ignore macOS function / navigation PUA scalars (F1-F12, Home, End, ForwardDelete) so they never commit text.
            if let scalar = chars.unicodeScalars.first, (0xF700...0xF8FF).contains(scalar.value) {
                return nil
            }
            if kind == .keypadChar {
                let raw = event.characters ?? chars
                let isPrintablePad = raw.unicodeScalars.count == 1
                    && (0x20...0x7E).contains(raw.unicodeScalars.first!.value)
                if !isPrintablePad {
                    return nil
                }
            }
        }

        let charValue: String
        if kind == .char || kind == .keypadChar {
            if control || option || command {
                charValue = chars.isEmpty ? (event.characters ?? "") : chars
            } else {
                charValue = event.characters ?? chars
            }
        } else {
            charValue = chars
        }
        return MacKeyEvent(
            kind: kind,
            character: charValue,
            shift: shift,
            control: control,
            option: option,
            command: command
        )
    }
}
