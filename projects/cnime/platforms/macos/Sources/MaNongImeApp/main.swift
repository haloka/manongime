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
    exit(0)
}

// Keep Objective-C runtime class registration alive across release dead-stripping.
_ = AppDelegate.self
_ = MaNongImeController.self

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
