package link.socie.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ImeOnboardingFlowTest {

    @Test
    fun misTapReturnBeforeEnablingTriggersRightSwitchHint() {
        val flow = ImeOnboardingFlow()
        flow.onLaunchEnableSettings(currentlyEnabled = false)
        assertTrue(flow.awaitingEnableSettingsReturn)

        val action = flow.onResume(enabled = false, isDefault = false)
        assertEquals(ImeOnboardingFlow.ReturnAction.HINT_TAP_RIGHT_SWITCH, action)
        assertFalse(flow.awaitingEnableSettingsReturn)
        assertTrue(flow.returnedWithoutEnablingHint)
        assertFalse(flow.pendingAutoShowPicker)
        assertFalse(flow.consumePendingAutoShowPicker(enabled = false, isDefault = false))
    }

    @Test
    fun returningAfterEnablingAutoQueuesPickerOnceOnly() {
        val flow = ImeOnboardingFlow()
        flow.onLaunchEnableSettings(currentlyEnabled = false)
        // First trip: mis-tap return sets hint
        assertEquals(
            ImeOnboardingFlow.ReturnAction.HINT_TAP_RIGHT_SWITCH,
            flow.onResume(enabled = false, isDefault = false),
        )
        assertTrue(flow.returnedWithoutEnablingHint)

        // Second trip: user actually toggles switch on and returns
        flow.onLaunchEnableSettings(currentlyEnabled = false)
        val action = flow.onResume(enabled = true, isDefault = false)
        assertEquals(ImeOnboardingFlow.ReturnAction.AUTO_SHOW_PICKER, action)
        assertFalse(flow.returnedWithoutEnablingHint)
        assertTrue(flow.pendingAutoShowPicker)

        // First window-focus event consumes the one-shot auto-picker request
        assertTrue(flow.consumePendingAutoShowPicker(enabled = true, isDefault = false))
        assertFalse(flow.pendingAutoShowPicker)

        // Dismissing the picker regains window focus; must NOT loop
        assertFalse(flow.consumePendingAutoShowPicker(enabled = true, isDefault = false))
    }

    @Test
    fun returningWhenAlreadyDefaultClearsAllPendingFlags() {
        val flow = ImeOnboardingFlow()
        flow.onLaunchEnableSettings(currentlyEnabled = false)

        val action = flow.onResume(enabled = true, isDefault = true)
        assertEquals(ImeOnboardingFlow.ReturnAction.NONE, action)
        assertFalse(flow.awaitingEnableSettingsReturn)
        assertFalse(flow.pendingAutoShowPicker)
        assertFalse(flow.returnedWithoutEnablingHint)
    }

    @Test
    fun ordinaryBackgroundResumeWithoutStep1LaunchDoesNothing() {
        val flow = ImeOnboardingFlow()
        assertEquals(
            ImeOnboardingFlow.ReturnAction.NONE,
            flow.onResume(enabled = false, isDefault = false),
        )
        assertEquals(
            ImeOnboardingFlow.ReturnAction.NONE,
            flow.onResume(enabled = true, isDefault = false),
        )
        assertFalse(flow.returnedWithoutEnablingHint)
        assertFalse(flow.pendingAutoShowPicker)
    }

    @Test
    fun step1LaunchWhenAlreadyEnabledDoesNotAutoPopPicker() {
        val flow = ImeOnboardingFlow()
        flow.onLaunchEnableSettings(currentlyEnabled = true)
        assertFalse(flow.awaitingEnableSettingsReturn)

        assertEquals(
            ImeOnboardingFlow.ReturnAction.NONE,
            flow.onResume(enabled = true, isDefault = false),
        )
        assertFalse(flow.pendingAutoShowPicker)
    }

    @Test
    fun step2ClickRequiresStep1UntilEnabled() {
        val flow = ImeOnboardingFlow()
        assertEquals(ImeOnboardingFlow.Step2Action.REQUIRE_STEP1, flow.onStep2Clicked(enabled = false))
        assertEquals(ImeOnboardingFlow.Step2Action.SHOW_PICKER, flow.onStep2Clicked(enabled = true))
    }

    @Test
    fun restoredStatePreservesAutoPickerAcrossRecreation() {
        val saved = ImeOnboardingFlow()
        saved.onLaunchEnableSettings(currentlyEnabled = false)
        assertEquals(
            ImeOnboardingFlow.ReturnAction.AUTO_SHOW_PICKER,
            saved.onResume(enabled = true, isDefault = false),
        )

        val restored = ImeOnboardingFlow(
            awaitingEnableSettingsReturn = saved.awaitingEnableSettingsReturn,
            pendingAutoShowPicker = saved.pendingAutoShowPicker,
            returnedWithoutEnablingHint = saved.returnedWithoutEnablingHint,
        )
        assertTrue(restored.consumePendingAutoShowPicker(enabled = true, isDefault = false))
        assertFalse(restored.consumePendingAutoShowPicker(enabled = true, isDefault = false))
    }
}
