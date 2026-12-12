import AppKit
import Carbon
import Foundation
import InputMethodKit
import MaNongImeUI

if CommandLine.arguments.contains("--register-tis") {
    let url = Bundle.main.bundleURL as CFURL
    let status = TISRegisterInputSource(url)
    if status != noErr {
        fputs("TISRegisterInputSource failed with OSStatus \(status)\n", stderr)
    }
    // Enable the input source automatically only on first install (or when explicitly asked via
    // --enable-tis), so upgrades respect users who intentionally disabled/removed it.
    let shouldEnable = !GlassChrome.defaults.bool(forKey: GlassChrome.initialEnableKey)
        || CommandLine.arguments.contains("--enable-tis")
    if shouldEnable, let bundleID = Bundle.main.bundleIdentifier {
        let filter = [kTISPropertyBundleID as String: bundleID] as CFDictionary
        let sources = TISCreateInputSourceList(filter, true)?.takeRetainedValue() as? [TISInputSource] ?? []
        var markInitialized = false
        for source in sources {
            func flag(_ key: CFString) -> Bool {
                guard let raw = TISGetInputSourceProperty(source, key) else { return false }
                let obj = Unmanaged<AnyObject>.fromOpaque(raw).takeUnretainedValue()
                guard CFGetTypeID(obj) == CFBooleanGetTypeID() else { return false }
                let boolean = Unmanaged<CFBoolean>.fromOpaque(raw).takeUnretainedValue()
                return CFBooleanGetValue(boolean)
            }
            if flag(kTISPropertyInputSourceIsEnabled) {
                markInitialized = true
                continue
            }
            guard flag(kTISPropertyInputSourceIsEnableCapable) else { continue }
            let enableStatus = TISEnableInputSource(source)
            if enableStatus == noErr {
                markInitialized = true
            } else {
                fputs("TISEnableInputSource failed with OSStatus \(enableStatus)\n", stderr)
            }
        }
        if markInitialized {
            GlassChrome.defaults.set(true, forKey: GlassChrome.initialEnableKey)
            GlassChrome.defaults.synchronize()
        }
    }
    exit(0)
}

// Keep Objective-C runtime class registration alive across release dead-stripping.
_ = AppDelegate.self
_ = MaNongImeController.self

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
