import AppKit
import Carbon
import CnimeMacosFfi
import MaNongImeShared
import SwiftUI

private final class NonActivatingStatusPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// Floating draggable non-activating status bar capsule controller + non-activating SwiftUI
/// quick menu & hover typing-speed micro-card.
public final class StatusBarPanelController: NSObject {
    private let panel: NonActivatingStatusPanel
    private let statusView: StatusBarView
    private var glassView: NSView?
    private weak var engine: MacImeEngine?

    private var quickMenuPanel: NonActivatingStatusPanel?
    private var quickMenuGlobalMouseMonitor: Any?
    private var quickMenuLocalMouseMonitor: Any?
    private var quickMenuGlobalKeyMonitor: Any?
    private var quickMenuLocalKeyMonitor: Any?

    private var speedHoverPanel: NonActivatingStatusPanel?
    private var speedHoverTimer: Timer?
    private var speedHoverGuardTimer: Timer?
    private var speedHoverGlobalKeyMonitor: Any?
    private var speedHoverLocalKeyMonitor: Any?
    private var speedHoverGlobalMouseMonitor: Any?
    private var speedHoverLocalMouseMonitor: Any?
    private var speedHoverPinnedByClick = false

    private var isDragging = false
    private var motion = SpeedReadoutMotion()
    private var motionTimer: Timer?

    public var onToggleField: ((String, Bool, UInt8?) -> Void)?
    public var onOpenSettings: (() -> Void)?
    public var onOpenSettingsTab: ((String?) -> Void)?
    /// Hook for SAFE-001 secure event input checks (defaults to Carbon `IsSecureEventInputEnabled()`).
    public var isSecureInputActive: () -> Bool = { IsSecureEventInputEnabled() }

    deinit {
        motionTimer?.invalidate()
        speedHoverTimer?.invalidate()
        speedHoverGuardTimer?.invalidate()
        removeQuickMenuMonitors()
        removeSpeedHoverMonitors()
        NotificationCenter.default.removeObserver(self)
    }

    public init(engine: MacImeEngine) {
        self.engine = engine
        let initialRect = NSRect(x: 0, y: 0, width: 224, height: StatusBarView.expandedHeight)
        self.panel = NonActivatingStatusPanel(
            contentRect: initialRect,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        self.panel.level = .statusBar
        self.panel.isFloatingPanel = true
        self.panel.hidesOnDeactivate = false
        self.panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        self.panel.isOpaque = false
        self.panel.backgroundColor = .clear
        self.panel.hasShadow = true

        self.statusView = StatusBarView(frame: initialRect)
        self.statusView.autoresizingMask = [.width, .height]
        super.init()
        applyChrome()

        self.statusView.onAction = { [weak self] action in
            self?.handleAction(action)
        }
        self.statusView.onContextMenu = { [weak self] _ in
            self?.toggleQuickMenu()
        }
        self.statusView.onSpeedHoverChanged = { [weak self] rect in
            self?.handleSpeedHoverChanged(rect)
        }
        self.statusView.onDragMoved = { [weak self] delta in
            self?.isDragging = true
            self?.dismissQuickMenu()
            self?.dismissSpeedHoverCard()
            self?.moveBy(delta: delta)
        }
        self.statusView.onDragEnded = { [weak self] in
            guard let self else { return }
            self.isDragging = false
            let mouse = NSEvent.mouseLocation
            let targetScreen = NSScreen.screens.first(where: { NSPointInRect(mouse, $0.frame) })
            let clamped = self.clampOrigin(
                self.panel.frame.origin,
                size: self.panel.frame.size,
                preferredScreen: targetScreen
            )
            self.panel.setFrameOrigin(clamped)
            self.persistCurrentOrigin()
        }

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleBackingPropertiesChanged),
            name: NSWindow.didChangeBackingPropertiesNotification,
            object: panel
        )
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleScreenParametersChanged),
            name: NSApplication.didChangeScreenParametersNotification,
            object: nil
        )
    }

    public func refresh(snapshot: MacStatusBarSnapshot, tokens: MacSkinTokens) {
        statusView.snapshot = snapshot
        statusView.tokens = tokens
        statusView.showsSpeedUnit = GlassChrome.showsSpeedUnit
        GlassChrome.matchAppearance(of: panel, dark: tokens.dark)

        // SAFE-001: silence and immediately dismiss speed hover card under secure input.
        if isSecureInputActive() || !snapshot.visible || !snapshot.speedometer {
            dismissSpeedHoverCard()
        }

        if !snapshot.visible {
            dismissQuickMenu()
            stopMotion(todayBest: snapshot.todayBestCpm)
            statusView.speedPanelImage = nil
            statusView.speedLabel = nil
            panel.orderOut(nil)
            return
        }

        let size = statusView.preferredSize()
        var origin = isDragging ? panel.frame.origin : resolvedOrigin(snapshot: snapshot, size: size)
        var movedSavedPosition = false
        if !isDragging, panel.isVisible, panel.frame.size != size,
           snapshot.rememberPosition, snapshot.hasSavedPosition {
            origin = clampOrigin(resizedOrigin(from: panel.frame, to: size), size: size)
            movedSavedPosition = true
        }
        panel.setFrame(NSRect(origin: origin, size: size), display: true)
        if statusView.glassMode {
            GlassChrome.setCornerRadius(size.height / 2, of: glassView)
        }
        if movedSavedPosition {
            persistCurrentOrigin()
        }

        if snapshot.speedometer, engine != nil {
            if snapshot.speedIsMatrix || snapshot.speedOff {
                stopMotion(todayBest: snapshot.todayBestCpm)
                renderSpeed(dark: tokens.dark)
            } else {
                let animating = motion.update(
                    cpm: snapshot.cpm,
                    todayBest: snapshot.todayBestCpm,
                    now: CACurrentMediaTime(),
                    reduceMotion: NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
                )
                renderSpeed(dark: tokens.dark)
                if animating {
                    startMotionTimer()
                } else {
                    stopMotionTimer()
                }
            }
        } else {
            stopMotion(todayBest: snapshot.todayBestCpm)
            statusView.speedPanelImage = nil
            statusView.speedLabel = nil
        }

        if quickMenuPanel?.isVisible == true {
            refreshQuickMenuContent(snapshot: snapshot, tokens: tokens)
        }
        if speedHoverPanel?.isVisible == true && !isSecureInputActive() {
            refreshSpeedHoverContent(snapshot: snapshot, tokens: tokens)
        }

        panel.invalidateShadow()
        if !panel.isVisible {
            panel.orderFrontRegardless()
        }
    }

    public func hide() {
        dismissQuickMenu()
        dismissSpeedHoverCard()
        stopMotion(todayBest: statusView.snapshot?.todayBestCpm)
        panel.orderOut(nil)
    }

    /// Draws the meter at the value it shows now (rolling toward the reading) with its effects.
    private func renderSpeed(dark: Bool) {
        guard let eng = engine else { return }
        let compact = statusView.snapshot?.collapsed ?? false
        let shown = motion.shownCpm
        let scale = Float(panel.backingScaleFactor > 0 ? panel.backingScaleFactor : 2.0)
        let frame = eng.renderSpeedPanelRgba(
            systemDark: dark,
            compact: compact,
            scaleFactor: scale,
            glass: statusView.glassMode,
            narrow: !statusView.showsSpeedUnit,
            previewCpm: nil,
            shownCpm: shown
        )
        statusView.speedPanelImage = RgbaImageHelper.cgImage(
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba
        )
        statusView.speedLabel = compact
            ? nil
            : eng.speedPanelLabel(systemDark: dark, glass: statusView.glassMode, previewCpm: nil, shownCpm: shown)
                .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
        let now = CACurrentMediaTime()
        if !compact && !statusView.glassMode && statusView.speedLabel != nil && motion.boostPhase(now: now) != nil {
            let trail = eng.renderSpeedPanelRgba(
                systemDark: dark,
                compact: false,
                scaleFactor: scale,
                glass: true,
                narrow: !statusView.showsSpeedUnit,
                previewCpm: nil,
                shownCpm: shown
            )
            statusView.speedBoostImage = RgbaImageHelper.cgImage(
                width: trail.width,
                height: trail.height,
                rgba: trail.rgba
            )
        } else {
            statusView.speedBoostImage = nil
        }
        applyEffectPhases(now: now)
    }

    private func applyEffectPhases(now: CFTimeInterval) {
        let readout = statusView.speedLabel != nil
        let boost = readout ? motion.boostPhase(now: now) : nil
        statusView.speedBoostPhase = boost
        if boost == nil {
            statusView.speedBoostImage = nil
        }
        statusView.speedRecordPhase = readout ? motion.recordPhase(now: now) : nil
    }

    private func startMotionTimer() {
        guard motionTimer == nil else { return }
        let timer = Timer(timeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in
            self?.stepMotion()
        }
        RunLoop.main.add(timer, forMode: .common)
        motionTimer = timer
    }

    private func stepMotion() {
        let now = CACurrentMediaTime()
        let before = motion.shownCpm
        let running = motion.step(now: now)
        if motion.shownCpm != before, let dark = statusView.tokens?.dark {
            renderSpeed(dark: dark)
        } else {
            applyEffectPhases(now: now)
        }
        if !running {
            stopMotionTimer()
        }
    }

    private func stopMotionTimer() {
        motionTimer?.invalidate()
        motionTimer = nil
    }

    private func stopMotion(todayBest: UInt32? = nil) {
        stopMotionTimer()
        motion.reset(todayBest: todayBest)
        statusView.speedBoostPhase = nil
        statusView.speedBoostImage = nil
        statusView.speedRecordPhase = nil
    }

    public func reloadChrome() {
        guard GlassChrome.isEnabled != statusView.glassMode else { return }
        applyChrome()
    }

    private func applyChrome() {
        glassView = GlassChrome.install(
            statusView,
            in: panel,
            glass: GlassChrome.isEnabled,
            cornerRadius: panel.frame.height / 2
        )
        statusView.glassMode = glassView != nil
    }

    private func handleAction(_ action: StatusBarView.Action) {
        guard let snap = statusView.snapshot else { return }
        switch action {
        case .toggleChinese:
            onToggleField?("chinese_mode", !snap.chineseMode, nil)
        case .toggleFullWidth:
            onToggleField?("full_width", !snap.fullWidth, nil)
        case .togglePunctuation:
            onToggleField?("chinese_punctuation", !snap.chinesePunctuation, nil)
        case .toggleTraditional:
            onToggleField?("traditional", !snap.traditional, nil)
        case .showSpeedPopover(let rect):
            if speedHoverPanel?.isVisible == true && speedHoverPinnedByClick {
                dismissSpeedHoverCard()
            } else {
                speedHoverPinnedByClick = true
                showSpeedHoverCard(anchorRectInView: rect)
            }
        case .toggleCollapse:
            dismissQuickMenu()
            dismissSpeedHoverCard()
            onToggleField?("toolbar_collapsed", !snap.collapsed, nil)
        case .openMenu:
            toggleQuickMenu()
        }
    }

    // MARK: - Self-Drawn Non-Activating Quick Menu (Wave 3)

    private func toggleQuickMenu() {
        if quickMenuPanel?.isVisible == true {
            dismissQuickMenu()
            return
        }
        showQuickMenu()
    }

    private func showQuickMenu() {
        guard let snap = statusView.snapshot, let tok = statusView.tokens else { return }
        dismissSpeedHoverCard()

        let menuPanel: NonActivatingStatusPanel
        if let existing = quickMenuPanel {
            menuPanel = existing
        } else {
            let created = NonActivatingStatusPanel(
                contentRect: NSRect(x: 0, y: 0, width: 268, height: 320),
                styleMask: [.borderless, .nonactivatingPanel],
                backing: .buffered,
                defer: false
            )
            created.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 1)
            created.isFloatingPanel = true
            created.hidesOnDeactivate = false
            created.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
            created.isOpaque = false
            created.backgroundColor = .clear
            created.hasShadow = true
            quickMenuPanel = created
            menuPanel = created
        }

        refreshQuickMenuContent(snapshot: snap, tokens: tok)
        menuPanel.contentView?.layoutSubtreeIfNeeded()
        let rawSize = menuPanel.contentView?.fittingSize ?? NSSize(width: 268, height: 320)
        let size = NSSize(width: max(rawSize.width, 268), height: max(rawSize.height, 180))
        let origin = anchoredPopupOrigin(popupSize: size, anchorFrame: panel.frame)
        menuPanel.setFrame(NSRect(origin: origin, size: size), display: true)
        GlassChrome.matchAppearance(of: menuPanel, dark: tok.dark)
        menuPanel.invalidateShadow()
        menuPanel.orderFrontRegardless()
        installQuickMenuMonitors()
    }

    private func refreshQuickMenuContent(snapshot: MacStatusBarSnapshot, tokens: MacSkinTokens) {
        guard let menuPanel = quickMenuPanel else { return }
        let rootView = StatusBarQuickMenuView(
            snapshot: snapshot,
            tokens: tokens,
            glassSupported: GlassChrome.isSupported,
            glassEnabled: GlassChrome.isEnabled,
            onToggleChinese: { [weak self] in
                self?.onToggleField?("chinese_mode", !snapshot.chineseMode, nil)
            },
            onToggleTraditional: { [weak self] in
                self?.onToggleField?("traditional", !snapshot.traditional, nil)
            },
            onTogglePunctuation: { [weak self] in
                self?.onToggleField?("chinese_punctuation", !snapshot.chinesePunctuation, nil)
            },
            onToggleFullWidth: { [weak self] in
                self?.onToggleField?("full_width", !snapshot.fullWidth, nil)
            },
            onToggleGlass: { [weak self] in
                self?.toggleGlassChrome()
            },
            onSelectSkin: { [weak self] skinId in
                self?.onToggleField?("skin", true, skinId)
            },
            onToggleOrientation: { [weak self] horizontal in
                self?.onToggleField?("orientation", horizontal, horizontal ? 1 : 0)
                self?.dismissQuickMenu()
            },
            onToggleCollapse: { [weak self] in
                self?.dismissQuickMenu()
                self?.onToggleField?("toolbar_collapsed", !snapshot.collapsed, nil)
            },
            onHideToolbar: { [weak self] in
                self?.dismissQuickMenu()
                self?.onToggleField?("toolbar_visible", false, nil)
            },
            onOpenPhrases: { [weak self] in
                self?.dismissQuickMenu()
                self?.openSettings(tabId: "phrases")
            },
            onOpenSettings: { [weak self] in
                self?.dismissQuickMenu()
                self?.openSettings(tabId: nil)
            }
        )
        if let hosting = menuPanel.contentView as? NSHostingView<StatusBarQuickMenuView> {
            hosting.rootView = rootView
        } else {
            let hosting = NSHostingView(rootView: rootView)
            hosting.wantsLayer = true
            hosting.layer?.backgroundColor = NSColor.clear.cgColor
            menuPanel.contentView = hosting
        }
        GlassChrome.matchAppearance(of: menuPanel, dark: tokens.dark)
    }

    public func dismissQuickMenu() {
        removeQuickMenuMonitors()
        quickMenuPanel?.orderOut(nil)
    }

    private func installQuickMenuMonitors() {
        removeQuickMenuMonitors()
        quickMenuGlobalMouseMonitor = NSEvent.addGlobalMonitorForEvents(
            matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
        ) { [weak self] _ in
            self?.dismissQuickMenu()
        }
        quickMenuLocalMouseMonitor = NSEvent.addLocalMonitorForEvents(
            matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
        ) { [weak self] event in
            guard let self, let menuPanel = self.quickMenuPanel, menuPanel.isVisible else {
                return event
            }
            let mouse = NSEvent.mouseLocation
            if !NSPointInRect(mouse, menuPanel.frame) && !NSPointInRect(mouse, self.panel.frame) {
                self.dismissQuickMenu()
            }
            return event
        }
        quickMenuGlobalKeyMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if event.keyCode == UInt16(kVK_Escape) {
                self?.dismissQuickMenu()
            }
        }
        quickMenuLocalKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if event.keyCode == UInt16(kVK_Escape) {
                self?.dismissQuickMenu()
                return nil
            }
            return event
        }
    }

    private func removeQuickMenuMonitors() {
        if let m = quickMenuGlobalMouseMonitor {
            NSEvent.removeMonitor(m)
            quickMenuGlobalMouseMonitor = nil
        }
        if let m = quickMenuLocalMouseMonitor {
            NSEvent.removeMonitor(m)
            quickMenuLocalMouseMonitor = nil
        }
        if let m = quickMenuGlobalKeyMonitor {
            NSEvent.removeMonitor(m)
            quickMenuGlobalKeyMonitor = nil
        }
        if let m = quickMenuLocalKeyMonitor {
            NSEvent.removeMonitor(m)
            quickMenuLocalKeyMonitor = nil
        }
    }

    private func toggleGlassChrome() {
        GlassChrome.isEnabled.toggle()
        GlassChrome.defaults.synchronize()
        GlassChrome.postDidChangeNotification()
        applyChrome()
        if let snap = statusView.snapshot, let tok = statusView.tokens {
            refresh(snapshot: snap, tokens: tok)
        }
        statusView.needsDisplay = true
    }

    private func openSettings(tabId: String?) {
        if let onOpenSettingsTab {
            onOpenSettingsTab(tabId)
        } else {
            if let tabId {
                SettingsNavigation.requestOpenTab(tabId)
            }
            onOpenSettings?()
        }
    }

    // MARK: - Non-Activating Speed Hover Micro-Card (SAFE-001 guarded)

    private func handleSpeedHoverChanged(_ rectInView: NSRect?) {
        speedHoverTimer?.invalidate()
        speedHoverTimer = nil

        guard let rect = rectInView else {
            if !speedHoverPinnedByClick {
                dismissSpeedHoverCard()
            }
            return
        }
        guard !isSecureInputActive(),
              !isDragging,
              quickMenuPanel?.isVisible != true else {
            dismissSpeedHoverCard()
            return
        }

        let timer = Timer(timeInterval: 0.26, repeats: false) { [weak self] _ in
            guard let self else { return }
            guard !self.isSecureInputActive(),
                  self.panel.isVisible,
                  !self.isDragging,
                  self.quickMenuPanel?.isVisible != true else {
                self.dismissSpeedHoverCard()
                return
            }
            self.speedHoverPinnedByClick = false
            self.showSpeedHoverCard(anchorRectInView: rect)
        }
        RunLoop.main.add(timer, forMode: .common)
        speedHoverTimer = timer
    }

    private func showSpeedHoverCard(anchorRectInView: NSRect) {
        guard !isSecureInputActive() else {
            dismissSpeedHoverCard()
            return
        }
        guard let eng = engine, let tok = statusView.tokens else { return }
        let snap = eng.statusBarSnapshot(systemDark: isSystemDarkAppearance())

        let cardPanel: NonActivatingStatusPanel
        if let existing = speedHoverPanel {
            cardPanel = existing
        } else {
            let created = NonActivatingStatusPanel(
                contentRect: NSRect(x: 0, y: 0, width: 248, height: 186),
                styleMask: [.borderless, .nonactivatingPanel],
                backing: .buffered,
                defer: false
            )
            created.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 1)
            created.isFloatingPanel = true
            created.hidesOnDeactivate = false
            created.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
            created.isOpaque = false
            created.backgroundColor = .clear
            created.hasShadow = true
            speedHoverPanel = created
            cardPanel = created
        }

        refreshSpeedHoverContent(snapshot: snap, tokens: tok)
        cardPanel.contentView?.layoutSubtreeIfNeeded()
        let rawSize = cardPanel.contentView?.fittingSize ?? NSSize(width: 248, height: 186)
        let size = NSSize(width: max(rawSize.width, 248), height: max(rawSize.height, 140))
        let rectInWindow = statusView.convert(anchorRectInView, to: nil)
        let screenAnchor = panel.convertToScreen(rectInWindow)
        let origin = anchoredPopupOrigin(popupSize: size, anchorFrame: screenAnchor)
        cardPanel.setFrame(NSRect(origin: origin, size: size), display: true)
        GlassChrome.matchAppearance(of: cardPanel, dark: tok.dark)
        cardPanel.invalidateShadow()
        cardPanel.orderFrontRegardless()
        installSpeedHoverGuards()
    }

    private func refreshSpeedHoverContent(snapshot: MacStatusBarSnapshot, tokens: MacSkinTokens) {
        guard let cardPanel = speedHoverPanel else { return }
        let rootView = SpeedHoverCardView(snapshot: snapshot, tokens: tokens)
        if let hosting = cardPanel.contentView as? NSHostingView<SpeedHoverCardView> {
            hosting.rootView = rootView
        } else {
            let hosting = NSHostingView(rootView: rootView)
            hosting.wantsLayer = true
            hosting.layer?.backgroundColor = NSColor.clear.cgColor
            cardPanel.contentView = hosting
        }
        GlassChrome.matchAppearance(of: cardPanel, dark: tokens.dark)
    }

    public func dismissSpeedHoverCard() {
        speedHoverTimer?.invalidate()
        speedHoverTimer = nil
        removeSpeedHoverMonitors()
        speedHoverPinnedByClick = false
        speedHoverPanel?.orderOut(nil)
    }

    /// Guards an open speed card with Esc dismissal, outside-click dismissal, and a 200ms SAFE-001
    /// secure-input check so entering a password field immediately hides the card even when idle.
    private func installSpeedHoverGuards() {
        removeSpeedHoverMonitors()
        speedHoverGlobalKeyMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if event.keyCode == UInt16(kVK_Escape) {
                self?.dismissSpeedHoverCard()
            }
        }
        speedHoverLocalKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if event.keyCode == UInt16(kVK_Escape) {
                self?.dismissSpeedHoverCard()
                return nil
            }
            return event
        }
        speedHoverGlobalMouseMonitor = NSEvent.addGlobalMonitorForEvents(
            matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
        ) { [weak self] _ in
            self?.dismissSpeedHoverCard()
        }
        speedHoverLocalMouseMonitor = NSEvent.addLocalMonitorForEvents(
            matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
        ) { [weak self] event in
            guard let self, let cardPanel = self.speedHoverPanel, cardPanel.isVisible else {
                return event
            }
            let mouse = NSEvent.mouseLocation
            if !NSPointInRect(mouse, cardPanel.frame) && !NSPointInRect(mouse, self.panel.frame) {
                self.dismissSpeedHoverCard()
            }
            return event
        }
        let guardTimer = Timer(timeInterval: 0.2, repeats: true) { [weak self] _ in
            guard let self else { return }
            if self.isSecureInputActive() || !self.panel.isVisible {
                self.dismissSpeedHoverCard()
            }
        }
        RunLoop.main.add(guardTimer, forMode: .common)
        speedHoverGuardTimer = guardTimer
    }

    private func removeSpeedHoverMonitors() {
        speedHoverGuardTimer?.invalidate()
        speedHoverGuardTimer = nil
        if let m = speedHoverGlobalKeyMonitor {
            NSEvent.removeMonitor(m)
            speedHoverGlobalKeyMonitor = nil
        }
        if let m = speedHoverLocalKeyMonitor {
            NSEvent.removeMonitor(m)
            speedHoverLocalKeyMonitor = nil
        }
        if let m = speedHoverGlobalMouseMonitor {
            NSEvent.removeMonitor(m)
            speedHoverGlobalMouseMonitor = nil
        }
        if let m = speedHoverLocalMouseMonitor {
            NSEvent.removeMonitor(m)
            speedHoverLocalMouseMonitor = nil
        }
    }

    private func anchoredPopupOrigin(popupSize: NSSize, anchorFrame: NSRect) -> NSPoint {
        let center = NSPoint(x: anchorFrame.midX, y: anchorFrame.midY)
        let screen = panel.screen
            ?? NSScreen.screens.first(where: { NSPointInRect(center, $0.frame) })
            ?? NSScreen.main ?? NSScreen.screens.first
        let vis = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let gap: CGFloat = 8

        var x = anchorFrame.midX - popupSize.width / 2
        x = min(max(x, vis.minX + 6), max(vis.minX + 6, vis.maxX - popupSize.width - 6))

        // Prefer above the status bar; flip below when near the top of the screen
        let aboveY = anchorFrame.maxY + gap
        let belowY = anchorFrame.minY - popupSize.height - gap
        let y: CGFloat
        if aboveY + popupSize.height <= vis.maxY - 6 {
            y = aboveY
        } else if belowY >= vis.minY + 6 {
            y = belowY
        } else {
            y = min(max(aboveY, vis.minY + 6), max(vis.minY + 6, vis.maxY - popupSize.height - 6))
        }
        return NSPoint(x: round(x), y: round(y))
    }

    @objc private func handleBackingPropertiesChanged() {
        guard panel.isVisible, let snap = statusView.snapshot, let tok = statusView.tokens else { return }
        if snap.speedometer, !snap.collapsed {
            renderSpeed(dark: tok.dark)
        }
    }

    @objc private func handleScreenParametersChanged() {
        guard panel.isVisible, !isDragging, let snap = statusView.snapshot, let tok = statusView.tokens else { return }
        refresh(snapshot: snap, tokens: tok)
    }

    private func moveBy(delta: NSPoint) {
        let origin = NSPoint(x: panel.frame.origin.x + delta.x, y: panel.frame.origin.y + delta.y)
        panel.setFrameOrigin(origin)
    }

    private func persistCurrentOrigin() {
        guard statusView.snapshot?.rememberPosition == true else { return }
        let f = panel.frame
        let center = NSPoint(x: f.midX, y: f.midY)
        let screen = panel.screen
            ?? NSScreen.screens.first(where: { NSPointInRect(center, $0.frame) })
            ?? NSScreen.main ?? NSScreen.screens.first
        let vis = screen?.visibleFrame ?? f
        let scale = max(1.0, Double(panel.backingScaleFactor > 0 ? panel.backingScaleFactor : (screen?.backingScaleFactor ?? 2.0)))
        let dpi = UInt16(round(scale * 96.0))
        let x = Int32(round(f.origin.x))
        let y = Int32(round(f.origin.y))
        let workLeft = Int32(round(vis.minX))
        let workBottom = Int32(round(vis.minY))
        let workRight = Int32(round(vis.maxX))
        let workTop = Int32(round(vis.maxY))
        try? engine?.saveToolbarPositionInWorkArea(
            x: x,
            y: y,
            workLeft: workLeft,
            workBottom: workBottom,
            workRight: workRight,
            workTop: workTop,
            dpi: dpi
        )
        if var snap = statusView.snapshot {
            snap.positionX = x
            snap.positionY = y
            snap.hasSavedPosition = true
            if workRight > workLeft && workTop > workBottom {
                snap.hasSavedWorkArea = true
                snap.savedWorkLeft = workLeft
                snap.savedWorkBottom = workBottom
                snap.savedWorkRight = workRight
                snap.savedWorkTop = workTop
            } else {
                snap.hasSavedWorkArea = false
            }
            statusView.snapshot = snap
        }
        ControlClient.notifyHostConfigChanged()
    }

    /// Preserves distance to the nearer horizontal and vertical work-area edges when restoring
    /// onto a monitor or resolution whose `visibleFrame` differs from where the position was saved.
    public static func resolveDockedOrigin(
        savedOrigin: NSPoint,
        savedWorkArea: NSRect?,
        targetWorkArea: NSRect,
        size: NSSize
    ) -> NSPoint {
        var pt = savedOrigin
        if let saved = savedWorkArea,
           abs(saved.minX - targetWorkArea.minX) > 1
           || abs(saved.minY - targetWorkArea.minY) > 1
           || abs(saved.maxX - targetWorkArea.maxX) > 1
           || abs(saved.maxY - targetWorkArea.maxY) > 1 {
            let keepRight = savedOrigin.x + size.width / 2 > saved.midX
            let keepTop = savedOrigin.y + size.height / 2 > saved.midY
            let x = keepRight
                ? targetWorkArea.maxX - (saved.maxX - (savedOrigin.x + size.width)) - size.width
                : targetWorkArea.minX + (savedOrigin.x - saved.minX)
            let y = keepTop
                ? targetWorkArea.maxY - (saved.maxY - (savedOrigin.y + size.height)) - size.height
                : targetWorkArea.minY + (savedOrigin.y - saved.minY)
            pt = NSPoint(x: x, y: y)
        }
        let x = min(max(pt.x, targetWorkArea.minX + 4), max(targetWorkArea.minX + 4, targetWorkArea.maxX - size.width - 4))
        let y = min(max(pt.y, targetWorkArea.minY + 4), max(targetWorkArea.minY + 4, targetWorkArea.maxY - size.height - 4))
        return NSPoint(x: round(x), y: round(y))
    }

    private func resolvedOrigin(snapshot: MacStatusBarSnapshot, size: NSSize) -> NSPoint {
        if snapshot.rememberPosition && snapshot.hasSavedPosition {
            let savedOrigin = NSPoint(x: CGFloat(snapshot.positionX), y: CGFloat(snapshot.positionY))
            let savedWork: NSRect? = snapshot.hasSavedWorkArea
                ? NSRect(
                    x: CGFloat(snapshot.savedWorkLeft),
                    y: CGFloat(snapshot.savedWorkBottom),
                    width: CGFloat(snapshot.savedWorkRight - snapshot.savedWorkLeft),
                    height: CGFloat(snapshot.savedWorkTop - snapshot.savedWorkBottom)
                )
                : nil
            let refRect = savedWork ?? NSRect(origin: savedOrigin, size: size)
            let center = NSPoint(x: savedOrigin.x + size.width / 2, y: savedOrigin.y + size.height / 2)
            let screen = NSScreen.screens.first(where: { NSPointInRect(center, $0.frame) })
                ?? (savedWork != nil ? NSScreen.screens.first(where: { $0.visibleFrame.intersects(refRect) }) : nil)
                ?? NSScreen.main ?? NSScreen.screens.first
            guard let vis = screen?.visibleFrame else { return savedOrigin }
            return Self.resolveDockedOrigin(
                savedOrigin: savedOrigin,
                savedWorkArea: savedWork,
                targetWorkArea: vis,
                size: size
            )
        }
        let visible = (NSScreen.main ?? NSScreen.screens.first)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
        return NSPoint(x: visible.maxX - size.width - 28, y: visible.minY + 42)
    }

    /// Windows' `resized_origin`: the edge of the screen nearer the bar's centre stays put.
    private func resizedOrigin(from frame: NSRect, to size: NSSize) -> NSPoint {
        let screen = NSScreen.screens.first(where: { NSPointInRect(NSPoint(x: frame.midX, y: frame.midY), $0.frame) })
            ?? NSScreen.main ?? NSScreen.screens.first
        let visible = screen?.visibleFrame ?? frame
        let keepRight = frame.midX > visible.midX
        return NSPoint(x: keepRight ? frame.maxX - size.width : frame.minX, y: frame.maxY - size.height)
    }

    private func clampOrigin(_ pt: NSPoint, size: NSSize, preferredScreen: NSScreen? = nil) -> NSPoint {
        let center = NSPoint(x: pt.x + size.width / 2, y: pt.y + size.height / 2)
        let screen = preferredScreen
            ?? NSScreen.screens.first(where: { NSPointInRect(center, $0.frame) })
            ?? NSScreen.main ?? NSScreen.screens.first
        guard let vis = screen?.visibleFrame else { return pt }
        let x = min(max(pt.x, vis.minX + 4), max(vis.minX + 4, vis.maxX - size.width - 4))
        let y = min(max(pt.y, vis.minY + 4), max(vis.minY + 4, vis.maxY - size.height - 4))
        return NSPoint(x: round(x), y: round(y))
    }
}
