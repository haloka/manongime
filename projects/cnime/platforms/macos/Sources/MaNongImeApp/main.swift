import AppKit
import Carbon
import Foundation
import InputMethodKit

if CommandLine.arguments.contains("--register-tis") {
    let url = Bundle.main.bundleURL as CFURL
    let status = TISRegisterInputSource(url)
    if status != noErr {
        fputs("TISRegisterInputSource failed with OSStatus \(status)\n", stderr)
    }
    // Also enable it, so a fresh install shows up in the input menu right away
    // instead of waiting for a re-login or a manual add in System Settings.
    if let bundleID = Bundle.main.bundleIdentifier {
        let filter = [kTISPropertyBundleID as String: bundleID] as CFDictionary
        let sources = TISCreateInputSourceList(filter, true)?.takeRetainedValue() as? [TISInputSource] ?? []
        for source in sources {
            func flag(_ key: CFString) -> Bool {
                guard let raw = TISGetInputSourceProperty(source, key) else { return false }
                return CFBooleanGetValue(Unmanaged<CFBoolean>.fromOpaque(raw).takeUnretainedValue())
            }
            guard flag(kTISPropertyInputSourceIsEnableCapable), !flag(kTISPropertyInputSourceIsEnabled) else { continue }
            let enableStatus = TISEnableInputSource(source)
            if enableStatus != noErr {
                fputs("TISEnableInputSource failed with OSStatus \(enableStatus)\n", stderr)
            }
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
