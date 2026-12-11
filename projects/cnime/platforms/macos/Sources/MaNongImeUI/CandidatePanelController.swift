import AppKit
import CnimeMacosFfi
import MaNongImeShared

private final class NonActivatingCandidatePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// Non-activating borderless floating NSPanel hosting [`CandidateCanvasView`].
public final class CandidatePanelController {
    private let panel: NonActivatingCandidatePanel
    private let canvas: CandidateCanvasView
    private var glassView: NSView?

    public init(
        onSelectCandidate: @escaping (UInt32) -> Void,
        onTurnPage: @escaping (Int32) -> Void
    ) {
        let initialRect = NSRect(x: 0, y: 0, width: 260, height: 140)
        self.panel = NonActivatingCandidatePanel(
            contentRect: initialRect,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        self.panel.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.popUpMenuWindow)) + 1)
        self.panel.isFloatingPanel = true
        self.panel.hidesOnDeactivate = false
        self.panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        self.panel.isOpaque = false
        self.panel.backgroundColor = .clear
        self.panel.hasShadow = true

        self.canvas = CandidateCanvasView(frame: initialRect)
        self.canvas.autoresizingMask = [.width, .height]
        self.canvas.onSelectCandidate = onSelectCandidate
        self.canvas.onTurnPage = onTurnPage
        self.panel.contentView = self.canvas
    }

    /// Re-hosts the canvas when the shared "玻璃效果" preference changed since the last update.
    private func syncChrome(tokens: MacSkinTokens) {
        let wantGlass = GlassChrome.isEnabled
        if wantGlass != canvas.glassMode {
            glassView = GlassChrome.install(canvas, in: panel, glass: wantGlass, cornerRadius: 0)
            canvas.glassMode = glassView != nil
        }
        // The glass follows the skin's light/dark look, so the skin's text colours read on it.
        GlassChrome.matchAppearance(of: panel, dark: tokens.dark)
    }

    public func update(viewModel: MacCandidateViewModel, tokens: MacSkinTokens, caretRect: NSRect) {
        syncChrome(tokens: tokens)
        guard viewModel.visible, (!viewModel.rows.isEmpty || !viewModel.preeditDisplay.isEmpty) else {
            hide()
            return
        }
        canvas.tokens = tokens
        canvas.viewModel = viewModel

        let size = canvas.preferredPanelSize()
        if canvas.glassMode {
            GlassChrome.setCornerRadius(canvas.glassCornerRadius(for: size), of: glassView)
        }
        let origin = CaretLocator.panelOrigin(caretRect: caretRect, panelSize: size)
        panel.setFrame(NSRect(origin: origin, size: size), display: true)
        panel.invalidateShadow()
        if !panel.isVisible {
            panel.orderFrontRegardless()
        }
    }

    public func hide() {
        if panel.isVisible {
            panel.orderOut(nil)
        }
    }
}
