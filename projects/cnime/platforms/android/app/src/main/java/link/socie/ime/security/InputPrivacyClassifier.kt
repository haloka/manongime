package link.socie.ime.security

import android.text.InputType
import android.view.inputmethod.EditorInfo
import uniffi.ime_ffi.InputFieldClass

/**
 * Classifies host EditorInfo into local-only physical cutoff vs normal collaborative input.
 *
 * ADR-01:
 * - Password / PIN input types trigger physical network cutoff ([InputFieldClass.PASSWORD]).
 * - Browser incognito mode (IME_FLAG_NO_PERSONALIZED_LEARNING) is treated identically to
 *   normal text fields ([InputFieldClass.NORMAL]) with no special branch.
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
