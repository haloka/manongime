import AppKit
import CnimeMacosFfi
import MaNongImeShared

private final class NonActivatingStatusPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// Floating draggable non-activating status bar capsule controller + speed matrix popover.
public final class StatusBarPanelController: NSObject {
    private let panel: NonActivatingStatusPanel
    private let statusView: StatusBarView
    private weak var engine: MacImeEngine?
    private var popover: NSPopover?
    private var isDragging = false
    private var motion = SpeedReadoutMotion()
    private var motionTimer: Timer?

    public var onToggleField: ((String, Bool, UInt8?) -> Void)?
    public var onOpenSettings: (() -> Void)?

    deinit {
        motionTimer?.invalidate()
        NotificationCenter.default.removeObserver(self)
    }

    public init(engine: MacImeEngine) {
        self.engine = engine
        let initialRect = NSRect(x: 0, y: 0, width: 260, height: 34)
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
        self.statusView.onContextMenu = { [weak self] event in
            self?.showContextMenu(event: event)
        }
        self.statusView.onDragMoved = { [weak self] delta in
            self?.isDragging = true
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

        if !snapshot.visible {
            stopMotion(todayBest: snapshot.todayBestCpm)
            statusView.speedPanelImage = nil
            statusView.speedLabel = nil
            panel.orderOut(nil)
            return
        }

        let size = statusView.preferredSize()
        var origin = isDragging ? panel.frame.origin : resolvedOrigin(snapshot: snapshot, size: size)
        // Folding, unfolding or a new item changed the width of a bar placed where the user left
        // it: keep the screen edge nearer to it fixed (as on Windows), so a bar parked at the
        // right folds into its right end and unfolds leftward, and remember the new spot.
        var movedSavedPosition = false
        if !isDragging, panel.isVisible, panel.frame.size != size,
           snapshot.rememberPosition, snapshot.hasSavedPosition {
            origin = clampOrigin(resizedOrigin(from: panel.frame, to: size), size: size)
            movedSavedPosition = true
        }
        panel.setFrame(NSRect(origin: origin, size: size), display: true)
        if movedSavedPosition {
            persistCurrentOrigin()
        }

        if snapshot.speedometer, !snapshot.collapsed, engine != nil {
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

        panel.invalidateShadow()
        if !panel.isVisible {
            panel.orderFrontRegardless()
        }
    }

    public func hide() {
        stopMotion(todayBest: statusView.snapshot?.todayBestCpm)
        panel.orderOut(nil)
    }

    /// Draws the meter at the value it shows now (rolling toward the reading) with its effects.
    private func renderSpeed(dark: Bool) {
        guard let eng = engine else { return }
        let shown = motion.shownCpm
        let scale = Float(panel.backingScaleFactor > 0 ? panel.backingScaleFactor : 2.0)
        let frame = eng.renderSpeedPanelRgba(
            systemDark: dark,
            compact: false,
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
        statusView.speedLabel = eng.speedPanelLabel(systemDark: dark, glass: statusView.glassMode, previewCpm: nil, shownCpm: shown)
            .map { ($0.text, $0.color.nsColor.withAlphaComponent(CGFloat($0.alpha))) }
        let now = CACurrentMediaTime()
        if !statusView.glassMode && statusView.speedLabel != nil && motion.boostPhase(now: now) != nil {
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
        // The after-images and glow belong to the seven-segment readout, not the dot matrix.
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
        // Common modes: keep animating while a menu is open or the bar is being dragged.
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

    /// Hosts the status view on system glass (macOS 26+, "玻璃效果" on) or directly, with the
    /// skin's own opaque surface and border.
    /// Applies a "玻璃效果" change made elsewhere (the settings app); `refreshStatusBar()` follows.
    public func reloadChrome() {
        guard GlassChrome.isEnabled != statusView.glassMode else { return }
        applyChrome()
    }

    private func applyChrome() {
        statusView.glassMode = GlassChrome.install(
            statusView,
            in: panel,
            glass: GlassChrome.isEnabled,
            cornerRadius: panel.frame.height / 2
        ) != nil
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
            toggleSpeedPopover(anchorRect: rect)
        case .toggleCollapse:
            onToggleField?("toolbar_collapsed", !snap.collapsed, nil)
        case .openMenu:
            let fakePoint = NSPoint(x: statusView.bounds.maxX - 16, y: statusView.bounds.maxY)
            let menu = buildContextMenu()
            menu.popUp(positioning: nil, at: fakePoint, in: statusView)
        }
    }

    private func toggleSpeedPopover(anchorRect: NSRect) {
        if let pop = popover, pop.isShown {
            pop.performClose(nil)
            return
        }
        guard let eng = engine else { return }
        let scale = Float(panel.backingScaleFactor > 0 ? panel.backingScaleFactor : 2.0)
        let matrix = eng.renderSpeedMatrixRgba(compact: false, scaleFactor: scale)
        let matrixImg = RgbaImageHelper.cgImage(width: matrix.width, height: matrix.height, rgba: matrix.rgba)

        let vc = NSViewController()
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 220, height: 110))
        let title = NSTextField(labelWithString: "今日打字速度统计")
        title.font = .boldSystemFont(ofSize: 12)
        title.frame = NSRect(x: 12, y: 80, width: 196, height: 18)
        root.addSubview(title)

        let snap = eng.statusBarSnapshot(systemDark: isSystemDarkAppearance())
        let statsLabel = NSTextField(labelWithString: "当前 \(snap.cpm) 字/分 · 今日 \(snap.todayUnits) 字 (最高 \(snap.todayBestCpm))")
        statsLabel.font = .systemFont(ofSize: 11)
        statsLabel.textColor = .secondaryLabelColor
        statsLabel.frame = NSRect(x: 12, y: 58, width: 196, height: 16)
        root.addSubview(statsLabel)

        if let cgImg = matrixImg {
            let imgView = NSImageView(frame: NSRect(x: 12, y: 12, width: 196, height: 38))
            imgView.image = NSImage(
                cgImage: cgImg,
                size: NSSize(width: CGFloat(matrix.width) / CGFloat(scale), height: CGFloat(matrix.height) / CGFloat(scale))
            )
            imgView.imageScaling = .scaleProportionallyUpOrDown
            root.addSubview(imgView)
        }
        vc.view = root

        let pop = NSPopover()
        pop.behavior = .transient
        pop.contentViewController = vc
        pop.show(relativeTo: anchorRect, of: statusView, preferredEdge: .minY)
        popover = pop
    }

    private func showContextMenu(event: NSEvent) {
        let menu = buildContextMenu()
        NSMenu.popUpContextMenu(menu, with: event, for: statusView)
    }

    private func buildContextMenu() -> NSMenu {
        let menu = NSMenu()
        let snap = statusView.snapshot

        let collapseTitle = (snap?.collapsed == true) ? "展开" : "折叠"
        let collapseItem = NSMenuItem(title: collapseTitle, action: #selector(menuToggleCollapse), keyEquivalent: "")
        collapseItem.target = self
        menu.addItem(collapseItem)

        // Brought back from the 码 menu bar item.
        let hideItem = NSMenuItem(title: "隐藏状态栏", action: #selector(menuHideToolbar), keyEquivalent: "")
        hideItem.target = self
        menu.addItem(hideItem)

        menu.addItem(.separator())

        // Off the bar since it follows the Windows layout; simplified/traditional is also in the
        // settings window. Full width is a session state, so it lives here only.
        let fullWidthItem = NSMenuItem(title: "全角字符", action: #selector(menuToggleFullWidth), keyEquivalent: "")
        fullWidthItem.target = self
        fullWidthItem.state = snap?.fullWidth == true ? .on : .off
        menu.addItem(fullWidthItem)
        let traditionalItem = NSMenuItem(title: "繁体中文", action: #selector(menuToggleTraditional), keyEquivalent: "")
        traditionalItem.target = self
        traditionalItem.state = snap?.traditional == true ? .on : .off
        menu.addItem(traditionalItem)

        menu.addItem(.separator())

        let skinSub = NSMenu()
        for skin in SkinMetadata.all {
            let item = NSMenuItem(title: skin.name, action: #selector(menuSelectSkin(_:)), keyEquivalent: "")
            item.target = self
            item.tag = Int(skin.id)
            if snap?.skinId == skin.id {
                item.state = .on
            }
            skinSub.addItem(item)
        }
        let skinParent = NSMenuItem(title: "皮肤", action: nil, keyEquivalent: "")
        skinParent.submenu = skinSub
        menu.addItem(skinParent)

        if GlassChrome.isSupported {
            let glassItem = NSMenuItem(title: "玻璃效果", action: #selector(menuToggleGlass), keyEquivalent: "")
            glassItem.target = self
            glassItem.state = GlassChrome.isEnabled ? .on : .off
            menu.addItem(glassItem)
        }

        menu.addItem(.separator())
        let settingsItem = NSMenuItem(title: "设置…", action: #selector(menuOpenSettings), keyEquivalent: ",")
        settingsItem.target = self
        menu.addItem(settingsItem)
        return menu
    }

    @objc private func menuToggleCollapse() {
        let current = statusView.snapshot?.collapsed ?? false
        onToggleField?("toolbar_collapsed", !current, nil)
    }

    @objc private func menuHideToolbar() {
        onToggleField?("toolbar_visible", false, nil)
    }

    @objc private func menuSelectSkin(_ sender: NSMenuItem) {
        onToggleField?("skin", true, UInt8(sender.tag))
    }

    @objc private func menuToggleFullWidth() {
        handleAction(.toggleFullWidth)
    }

    @objc private func menuToggleTraditional() {
        handleAction(.toggleTraditional)
    }

    @objc private func menuToggleGlass() {
        GlassChrome.isEnabled.toggle()
        GlassChrome.defaults.synchronize()
        GlassChrome.postDidChangeNotification()
        applyChrome()
        // Re-render the meter for the new chrome (transparent on glass, panel colour otherwise).
        if let snap = statusView.snapshot, let tok = statusView.tokens {
            refresh(snapshot: snap, tokens: tok)
        }
        statusView.needsDisplay = true
    }

    @objc private func menuOpenSettings() {
        onOpenSettings?()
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
