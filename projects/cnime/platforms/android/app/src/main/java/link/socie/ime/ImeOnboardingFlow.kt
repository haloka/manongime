package link.socie.ime

/**
 * Pure state machine coordinating the two-step Android IME onboarding wizard inside
 * [SettingsActivity]:
 * 1. Opening `Settings.ACTION_INPUT_METHOD_SETTINGS` ("屏幕键盘") to enable the IME.
 * 2. Showing the system input method picker (`InputMethodManager.showInputMethodPicker`)
 *    once enabled so the user can select MaNongIme as default.
 *
 * Specifically handles Android 14+'s `TwoTargetPreference` pitfall where tapping the IME title
 * instead of the right-side toggle invokes `android:settingsActivity` and bounces back to
 * [SettingsActivity] before the IME is actually enabled.
 */
internal class ImeOnboardingFlow(
    awaitingEnableSettingsReturn: Boolean = false,
    pendingAutoShowPicker: Boolean = false,
    returnedWithoutEnablingHint: Boolean = false,
) {
    enum class ReturnAction {
        NONE,
        HINT_TAP_RIGHT_SWITCH,
        AUTO_SHOW_PICKER,
    }

    enum class Step2Action {
        SHOW_PICKER,
        REQUIRE_STEP1,
    }

    var awaitingEnableSettingsReturn: Boolean = awaitingEnableSettingsReturn
        private set
    var pendingAutoShowPicker: Boolean = pendingAutoShowPicker
        private set
    var returnedWithoutEnablingHint: Boolean = returnedWithoutEnablingHint
        private set

    /** Call right after successfully launching `Settings.ACTION_INPUT_METHOD_SETTINGS`. */
    fun onLaunchEnableSettings(currentlyEnabled: Boolean) {
        if (!currentlyEnabled) {
            awaitingEnableSettingsReturn = true
            pendingAutoShowPicker = false
        }
    }

    /**
     * Call from `Activity.onResume` with the freshly read IME status.
     * Returns any one-shot UX action to perform after returning from system settings.
     */
    fun onResume(enabled: Boolean, isDefault: Boolean): ReturnAction {
        if (enabled) {
            returnedWithoutEnablingHint = false
        }
        if (enabled && isDefault) {
            awaitingEnableSettingsReturn = false
            pendingAutoShowPicker = false
            return ReturnAction.NONE
        }
        if (!awaitingEnableSettingsReturn) {
            return ReturnAction.NONE
        }
        awaitingEnableSettingsReturn = false
        return if (!enabled) {
            returnedWithoutEnablingHint = true
            pendingAutoShowPicker = false
            ReturnAction.HINT_TAP_RIGHT_SWITCH
        } else {
            pendingAutoShowPicker = true
            ReturnAction.AUTO_SHOW_PICKER
        }
    }

    /**
     * Call once the Activity window holds focus (e.g. `onWindowFocusChanged(true)`).
     * Atomically consumes the one-shot auto-picker flag so dismissing the picker cannot loop.
     */
    fun consumePendingAutoShowPicker(enabled: Boolean, isDefault: Boolean): Boolean {
        if (!pendingAutoShowPicker) return false
        pendingAutoShowPicker = false
        return enabled && !isDefault
    }

    /** Evaluates tapping "2. 切换为默认" so un-enabled users get clear guidance first. */
    fun onStep2Clicked(enabled: Boolean): Step2Action =
        if (enabled) Step2Action.SHOW_PICKER else Step2Action.REQUIRE_STEP1
}
