package link.socie.ime.security

import android.text.InputType
import android.view.inputmethod.EditorInfo
import uniffi.ime_ffi.InputFieldClass

/**
 * Classifies host EditorInfo into password/PIN input vs regular text input.
 *
 * Privacy boundaries:
 * - Password / PIN input types classify as [InputFieldClass.PASSWORD] (ASCII password layout,
 *   privacy banner, and physical network cutoff).
 * - Browser incognito mode (`IME_FLAG_NO_PERSONALIZED_LEARNING`) stays [InputFieldClass.NORMAL]
 *   here so local Chinese typing remains available, while [InputPrivacyGuard] (`isSensitiveContext` /
 *   `isSensitiveInput`) enforces full-pipeline privacy isolation: cutting off P2P/mDNS, disabling
 *   personal learning and recent-symbol recording, and blocking clipboard capture/sync.
 */
object InputPrivacyClassifier {
    fun classify(info: EditorInfo?): InputFieldClass {
        if (info == null) return InputFieldClass.NORMAL
        val inputClass = info.inputType and InputType.TYPE_MASK_CLASS
        val variation = info.inputType and InputType.TYPE_MASK_VARIATION
        return when (inputClass) {
            InputType.TYPE_CLASS_TEXT -> when (variation) {
                InputType.TYPE_TEXT_VARIATION_PASSWORD,
                InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD,
                InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD -> InputFieldClass.PASSWORD
                else -> InputFieldClass.NORMAL
            }
            InputType.TYPE_CLASS_NUMBER -> when (variation) {
                InputType.TYPE_NUMBER_VARIATION_PASSWORD -> InputFieldClass.PASSWORD
                else -> InputFieldClass.NORMAL
            }
            else -> InputFieldClass.NORMAL
        }
    }
}
