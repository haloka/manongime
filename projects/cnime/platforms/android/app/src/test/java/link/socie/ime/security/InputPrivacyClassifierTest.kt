package link.socie.ime.security

import android.text.InputType
import android.view.inputmethod.EditorInfo
import org.junit.Assert.assertEquals
import org.junit.Test
import uniffi.ime_ffi.InputFieldClass

class InputPrivacyClassifierTest {

    private fun editorWith(inputType: Int, imeOptions: Int = 0): EditorInfo = EditorInfo().apply {
        this.inputType = inputType
        this.imeOptions = imeOptions
    }

    @Test
    fun nullEditorInfoIsNormal() {
        assertEquals(InputFieldClass.NORMAL, InputPrivacyClassifier.classify(null))
    }

    @Test
    fun allPasswordVariationsTriggerPhysicalCutoff() {
        val passwordTypes = listOf(
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD,
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD,
            InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD,
        )
        for (type in passwordTypes) {
            assertEquals(
                "Expected PASSWORD for inputType=$type",
                InputFieldClass.PASSWORD,
                InputPrivacyClassifier.classify(editorWith(type)),
            )
        }
    }

    @Test
    fun regularAndIncognitoFieldsStayNormal() {
        val normalTypes = listOf(
            InputType.TYPE_CLASS_TEXT,
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI,
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
            InputType.TYPE_CLASS_NUMBER,
            InputType.TYPE_CLASS_PHONE,
        )
        for (type in normalTypes) {
            assertEquals(
                InputFieldClass.NORMAL,
                InputPrivacyClassifier.classify(editorWith(type, EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING)),
            )
        }
    }
}
