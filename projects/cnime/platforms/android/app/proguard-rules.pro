-keepattributes *Annotation*
-keep class uniffi.ime_ffi.** { *; }
-keep class com.sun.jna.** { *; }
-keep,includedescriptorclasses class org.rustls.platformverifier.** { *; }
-keep class link.socie.ime.security.RustlsInit {
    private static native void nativeInit(android.content.Context);
}
-dontwarn java.awt.**
