import AppKit

/// Mac-only "玻璃效果" preference shared by the status bar and the candidate window: on macOS 26+
/// both float on system glass (`NSGlassEffectView`) instead of the skin's opaque surface.
/// Kept in a defaults suite both the input method and the settings app read (each app's own
/// defaults are separate), outside the input config shared with Windows.
public enum GlassChrome {
    public static let defaultsKey = "MaNongImeStatusBarGlass"
    public static let suiteName = "com.manongime.inputmethod.shared"
    public static let didChangeNotification = Notification.Name("com.manongime.inputmethod.MaNongIme.GlassChromeDidChange")
    public static let initialEnableKey = "MaNongImeDidInitialEnable"

    public static func postDidChangeNotification() {
        DistributedNotificationCenter.default().postNotificationName(
            didChangeNotification,
            object: nil,
            userInfo: nil,
            deliverImmediately: true
        )
    }

    /// The shared suite. The first read moves a value set before the suite existed (in the input
    /// method's own defaults, from the status bar menu) into it.
    public static let defaults: UserDefaults = {
        let shared = UserDefaults(suiteName: suiteName) ?? .standard
        if shared.object(forKey: defaultsKey) == nil, let old = UserDefaults.standard.object(forKey: defaultsKey) as? Bool {
            shared.set(old, forKey: defaultsKey)
            UserDefaults.standard.removeObject(forKey: defaultsKey)
        }
        return shared
    }()

    public static var isSupported: Bool {
        if #available(macOS 26.0, *) { return true }
        return false
    }

    public static var isEnabled: Bool {
        get {
            isSupported && (defaults.object(forKey: defaultsKey) as? Bool ?? true)
        }
        set {
            defaults.set(newValue, forKey: defaultsKey)
        }
    }

    /// Mac-only "字/分" switch for the status bar's speed meter, in the same suite. Off: the meter
    /// shows only its digits and narrows to fit them.
    public static let speedUnitKey = "MaNongImeSpeedUnitLabel"

    public static var showsSpeedUnit: Bool {
        get { defaults.object(forKey: speedUnitKey) as? Bool ?? true }
        set { defaults.set(newValue, forKey: speedUnitKey) }
    }

    /// Puts `content` into `panel`, wrapped in a glass view with `cornerRadius` when `glass`.
    /// Returns the glass view (keep it to change the radius later: the glass hosts `content` in
    /// an inner container, so `content.superview` is not the glass view), or nil without glass.
    @discardableResult
    public static func install(_ content: NSView, in panel: NSPanel, glass: Bool, cornerRadius: CGFloat) -> NSView? {
        let frame = NSRect(origin: .zero, size: panel.frame.size)
        content.removeFromSuperview()
        content.frame = frame
        if glass, #available(macOS 26.0, *) {
            let view = NSGlassEffectView(frame: frame)
            view.autoresizingMask = [.width, .height]
            view.style = .regular
            view.cornerRadius = cornerRadius
            view.contentView = content
            panel.contentView = view
            // The glass draws its own soft shadow; a window shadow would add a second outline.
            panel.hasShadow = false
            panel.invalidateShadow()
            return view
        }
        panel.contentView = content
        panel.hasShadow = true
        panel.invalidateShadow()
        return nil
    }

    /// Gives `window` (and so its glass) the skin's light or dark look.
    public static func matchAppearance(of window: NSWindow, dark: Bool) {
        let name: NSAppearance.Name = dark ? .darkAqua : .aqua
        if window.appearance?.name != name {
            window.appearance = NSAppearance(named: name)
        }
    }

    /// Sets the corner radius of a glass view returned by `install`.
    public static func setCornerRadius(_ radius: CGFloat, of glass: NSView?) {
        if #available(macOS 26.0, *), let glass = glass as? NSGlassEffectView, glass.cornerRadius != radius {
            glass.cornerRadius = radius
        }
    }
}

/// Hosts a candidate window or status bar preview (settings app) the way the input method shows
/// it: at `contentSize` on system glass when `glass`, otherwise filling the host as before.
public final class GlassPreviewHost: NSView {
    public let content: NSView
    private var glassView: NSView?

    public init(content: NSView) {
        self.content = content
        super.init(frame: .zero)
        addSubview(content)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    public override var isFlipped: Bool { true }

    public func update(glass: Bool, contentSize: NSSize, cornerRadius: CGFloat) {
        let useGlass: Bool
        if #available(macOS 26.0, *) { useGlass = glass } else { useGlass = false }
        if useGlass, #available(macOS 26.0, *) {
            let view = (glassView as? NSGlassEffectView) ?? {
                let created = NSGlassEffectView(frame: .zero)
                created.style = .regular
                return created
            }()
            if view !== glassView {
                content.removeFromSuperview()
                view.contentView = content
                addSubview(view)
                glassView = view
            }
            view.cornerRadius = cornerRadius
            view.frame = NSRect(origin: NSPoint(x: 0, y: 0), size: contentSize)
            content.frame = NSRect(origin: .zero, size: contentSize)
        } else {
            if let view = glassView {
                if #available(macOS 26.0, *) {
                    (view as? NSGlassEffectView)?.contentView = nil
                }
                view.removeFromSuperview()
                glassView = nil
            }
            if content.superview !== self {
                content.removeFromSuperview()
                addSubview(content)
            }
            content.autoresizingMask = []
            content.frame = NSRect(origin: .zero, size: contentSize)
        }
        content.needsDisplay = true
    }
}
