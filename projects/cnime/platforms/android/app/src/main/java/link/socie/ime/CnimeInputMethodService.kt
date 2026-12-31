package link.socie.ime

import android.app.ActivityManager
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.content.res.Configuration
import android.inputmethodservice.InputMethodService
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.os.SystemClock
import android.text.InputType
import android.util.Log
import android.view.KeyEvent
import android.view.View
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.Toast
import java.io.File
import java.io.FileOutputStream
import java.lang.ref.WeakReference
import java.nio.charset.StandardCharsets
import java.util.TimeZone
import java.util.UUID
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import link.socie.ime.p2p.CrdtV3SyncCommitHelper
import link.socie.ime.p2p.LocalNetworkInterfaceCollector
import link.socie.ime.p2p.MdnsPeerDiscovery
import link.socie.ime.p2p.NetProtocolV2Ui
import link.socie.ime.p2p.NetworkReconnectCoordinator
import link.socie.ime.p2p.P2pIdleCutoffCoordinator
import link.socie.ime.p2p.PeerChannelLabels
import link.socie.ime.p2p.PeerLinkStateCoordinator
import link.socie.ime.p2p.RemoteRerankCoordinator
import link.socie.ime.p2p.SensitiveP2pLifecycleCoordinator
import link.socie.ime.p2p.WifiLowLatencyLockGuard
import link.socie.ime.security.ClipboardEntry
import link.socie.ime.security.ClipboardSecurityPolicy
import link.socie.ime.security.HubRevocationRetryCoordinator
import link.socie.ime.security.InputPrivacyGuard
import link.socie.ime.security.KeystoreClipboardStore
import link.socie.ime.security.KeystoreCredentialsStore
import link.socie.ime.security.KeystoreUserDataStore
import link.socie.ime.security.RustlsInit
import link.socie.ime.ui.CandidatePanel
import link.socie.ime.ui.ClipboardPanel
import link.socie.ime.ui.EditOp
import link.socie.ime.ui.EnterSpec
import link.socie.ime.ui.ExpandedT9CandidateInput
import link.socie.ime.ui.ExpandedT9Partitioner
import link.socie.ime.ui.KeyAction
import link.socie.ime.ui.KeyIcon
import link.socie.ime.ui.KeySpec
import link.socie.ime.ui.KeyboardLayout
import link.socie.ime.ui.KeyboardRoot
import link.socie.ime.ui.KeyboardTheme
import link.socie.ime.ui.KeyboardView
import link.socie.ime.ui.Layouts
import link.socie.ime.ui.PopupOverlay
import link.socie.ime.ui.ShiftState
import link.socie.ime.ui.Skins
import link.socie.ime.ui.SymbolFamily
import link.socie.ime.ui.TopBar
import link.socie.ime.ui.shouldRouteKeyTextToT9Separator
import uniffi.ime_ffi.AutoCrdtSyncOutcomeFfi
import uniffi.ime_ffi.ClipboardSyncItemFfi
import uniffi.ime_ffi.DevicePerformanceReport
import uniffi.ime_ffi.InputFieldClass
import uniffi.ime_ffi.MobileImeSession
import uniffi.ime_ffi.PendingLuaProposalFfi
import uniffi.ime_ffi.RunMode
import uniffi.ime_ffi.T9SidebarKind
import uniffi.ime_ffi.T9SlotConstraint as FfiT9SlotConstraint
import uniffi.ime_ffi.convertScriptToSimplified
import uniffi.ime_ffi.evaluateDevicePerformance
import uniffi.ime_ffi.isHubAccountLinked
import uniffi.ime_ffi.listTrustedPeers
import uniffi.ime_ffi.mergeHubCredentialsUpdate
import uniffi.ime_ffi.unlinkHubAccountIfTokenSha384Matches

class CnimeInputMethodService :
    InputMethodService(),
    KeyboardView.Listener,
    TopBar.Listener,
    CandidatePanel.Listener,
    ClipboardPanel.Listener {

    private enum class Panel { LETTERS, NUMBERS, SYMBOLS, EDIT, NUMPAD, CLIPBOARD }

    private enum class Lang { ZH, EN }

    /** What the 符号 family shows: the category grid, the 全部分类 picker, 全部分区, or hex entry. */
    private enum class SymbolView { GRID, PICKER, BLOCKS, HEX }

    /**
     * A candidate and how many bytes of the composing pinyin it converts (0 = all of it).
     * [extra]: an emoji, symbol, or custom phrase offered locally, never sent to the PC.
     * [custom]: a user-defined custom phrase (still eligible for single-backspace undo commit).
     */
    private data class Cand(
        val text: String,
        val pinyin: String,
        val consumed: Int,
        val fromPc: Boolean,
        val extra: Boolean = false,
        val custom: Boolean = false,
        val isTailCompletion: Boolean = false,
        val baseScore: Float? = null,
        val isLowConfidence: Boolean = false,
        val syllableSpans: List<T9Span> = emptyList(),
    )
    private data class LocalMeta(
        val pinyin: String,
        val consumed: Int,
        val isTailCompletion: Boolean = false,
        val baseScore: Float? = null,
        val syllableSpans: List<T9Span> = emptyList(),
    )
    private data class DecodeOutput(
        val epoch: ULong,
        val generation: ULong,
        val left: String,
        val isT9: Boolean,
        val normalizedPinyin: String,
        val t9PinyinDisplay: String,
        val t9LockedSnapshot: List<String>,
        val t9DigitsSnapshot: String,
        val t9HasValidDecode: Boolean,
        val t9Sidebar: List<String>,
        val t9SidebarConsumed: List<Int>,
        val t9SidebarKinds: List<T9SidebarKind>,
        val t9SlotOptionsSlot: Pair<Int, Int>? = null,
        val t9SlotOptions: List<Layouts.T9CollapsedSlotOption> = emptyList(),
        val customMatches: List<CustomPhrase>,
        val extras: List<Cand>,
        val candidates: List<Cand>,
        val localMeta: Map<String, LocalMeta>,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val p2pExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val beaconExecutor: ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "cnime-link-beacon").apply { isDaemon = true }
    }
    private val rerankExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val lexiconLoader: ExecutorService = Executors.newSingleThreadExecutor()
    private val userDataExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    @Volatile private var lastBeaconKey: String = ""
    @Volatile private var lastBeaconAtElapsed: Long = 0L
    private val decodeInputSeq = AtomicLong(0)
    private val decodeDoneSeq = AtomicLong(0)
    private val prefsListener = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        when (key) {
            ImePrefs.KEY_SKIN, ImePrefs.KEY_THEME -> {
                applyTheme()
                render()
            }
            ImePrefs.KEY_ZH_LAYOUT -> {
                val nextT9 = ImePrefs.zhLayout(this) == ImePrefs.ZH_LAYOUT_T9
                if (nextT9 != zhT9) {
                    if (hasComposition()) commitAllComposition()
                    zhT9 = nextT9
                    render()
                }
            }
            ImePrefs.KEY_HEIGHT_PRESET -> {
                root?.setHeightScale(KeyHeightPreset.factorFor(ImePrefs.heightPreset(this)))
            }
            ImePrefs.KEY_HALF_PUNCT -> {
                halfPunct = ImePrefs.halfPunct(this)
                render()
            }
            ImePrefs.KEY_RUBY -> {
                ruby = ImePrefs.ruby(this)
                render()
            }
            ImePrefs.KEY_TRADITIONAL -> {
                traditionalOutput = ImePrefs.traditionalOutput(this)
                session?.setTraditionalOutput(traditionalOutput)
                if (hasComposition() && !emojiSearch) updateComposition() else renderTopBar()
            }
            ImePrefs.KEY_FUZZY_INITIALS, ImePrefs.KEY_FUZZY_FINALS -> {
                fuzzyInitials = ImePrefs.fuzzyInitials(this)
                fuzzyFinals = ImePrefs.fuzzyFinals(this)
                session?.setFuzzyPinyin(fuzzyInitials, fuzzyFinals)
                if (hasComposition() && !emojiSearch) updateComposition()
            }
            ImePrefs.KEY_INLINE_COMPOSING -> {
                inlineComposingEnabled = ImePrefs.inlineComposing(this)
                syncInlineComposing()
            }
            ImePrefs.KEY_CUSTOM_PHRASES -> {
                val loaded = ImePrefs.customPhrases(this)
                customPhraseSnapshot = CustomPhraseSnapshot(loaded, CustomPhraseStore.buildT9Index(loaded))
                if (hasComposition() && !emojiSearch) updateComposition()
            }
            ImePrefs.KEY_PINYIN_SYMBOLS -> if (hasComposition() && !emojiSearch) updateComposition()
            ImePrefs.KEY_NEXT_WORD -> {
                if (!ImePrefs.nextWord(this)) {
                    clearPrediction(clearChain = true)
                    renderTopBar()
                }
            }
            ImePrefs.KEY_LEARNING -> {
                val enabled = ImePrefs.learning(this)
                val s = session
                if (s != null) {
                    submitSafe(userDataExecutor) {
                        runCatching { s.setLearningEnabled(enabled) }
                        if (s.hasDirtyUserData()) {
                            mainHandler.post { scheduleUserDataFlush() }
                        }
                    }
                }
                if (hasComposition() && !emojiSearch) updateComposition()
            }
            ImePrefs.KEY_CLEAR_LEARNING_SEQ -> {
                mainHandler.removeCallbacks(flushUserDataRunnable)
                val s = session
                val learningOn = ImePrefs.learning(this)
                submitSafe(userDataExecutor) {
                    runCatching {
                        if (s != null) {
                            s.clearUserData()
                            runCatching { s.takeIncomingClipboardItems() }
                            val snap = s.exportUserDataSnapshot()
                            userDataStore.save(snap.bytes)
                            s.markUserDataSaved(snap.seq)
                            runCatching { File(filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).delete() }
                        } else {
                            // Never delete the file raw — preserve bumped clear_epoch so peers don't resurrect old terms.
                            val existing = userDataStore.load()
                            val tmp = MobileImeSession(RunMode.LOCAL_ONLY)
                            try {
                                runCatching {
                                    tmp.setSyncWatermarksPath(File(filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).absolutePath)
                                }
                                if (existing != null) tmp.loadUserDataBytes(existing)
                                tmp.clearUserData()
                                tmp.setLearningEnabled(learningOn)
                                val snap = tmp.exportUserDataSnapshot()
                                userDataStore.save(snap.bytes)
                                tmp.markUserDataSaved(snap.seq)
                                runCatching { File(filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).delete() }
                            } finally {
                                runCatching { tmp.close() }
                            }
                        }
                        clipboardStore.clearAll()
                        mainHandler.post {
                            clipboardEntries = emptyList()
                            dismissClipboardPill()
                            if (panel == Panel.CLIPBOARD && !isPassword) render()
                        }
                    }.onFailure { Log.w(TAG, "clear user data failed", it) }
                }
                if (hasComposition() && !emojiSearch) updateComposition()
            }
            ImePrefs.KEY_USER_DATA_RELOAD_SEQ -> {
                val s = session
                val learningOn = ImePrefs.learning(this)
                if (s != null) {
                    submitSafe(userDataExecutor) {
                        runCatching {
                            val saved = userDataStore.load()
                            if (saved != null) s.loadUserDataBytes(saved)
                            s.setLearningEnabled(learningOn)
                        }.onFailure { Log.w(TAG, "reload user data failed", it) }
                    }
                }
            }
            ImePrefs.KEY_RUN_MODE -> {
                val nextMode = resolveEffectiveRunMode()
                runMode = nextMode
                session?.setRunMode(nextMode)
                if (nextMode == RunMode.LOCAL_ONLY) {
                    idleCutoffCoordinator.cancelPendingCheck()
                    remoteRerankCoordinator.cancelPendingAndInFlight()
                    networkReconnectCoordinator.onLocalOnlyModeEntered()
                    ImePrefs.lastPeerFailReason = ""
                    updateActivePeer(null)
                    peerLinkStateCoordinator.onLocalOnlyModeEntered()
                    cancelActiveMdns()
                    val s = session
                    if (s != null) submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
                } else {
                    // Bump epoch so switching LOCAL_ONLY -> collaborative within the same editor
                    // advances past mdnsCancelledEpoch and allows fresh mDNS discovery.
                    bumpEpoch()
                    resetMdnsCooldown()
                    if (!isSensitiveInput) {
                        flushPendingNetworkRebindIfNeeded()
                        triggerLazyPeerWakeup()
                    }
                }
                syncWifiLowLatencyLock()
                refreshLink()
                renderTopBar()
            }
            ImePrefs.KEY_P2P_RELOAD_SEQ -> {
                resetMdnsCooldown()
                latencies.clear()
                reloadP2pConfiguration()
            }
            ImePrefs.KEY_CLIPBOARD_SYNC -> {
                val enabled = ImePrefs.clipboardSync(this)
                session?.setClipboardSyncEnabled(enabled)
                if (!enabled) {
                    mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
                    dismissClipboardPill()
                    renderTopBar()
                } else if (inputViewVisible && !isSensitiveInput) {
                    scheduleClipboardPoll()
                }
            }
        }
    }

    @Volatile private var session: MobileImeSession? = null
    private lateinit var credentialsStore: KeystoreCredentialsStore
    private lateinit var userDataStore: KeystoreUserDataStore
    private lateinit var clipboardStore: KeystoreClipboardStore
    private var clipboardListener: ClipboardManager.OnPrimaryClipChangedListener? = null
    private var clipboardEntries: List<ClipboardEntry> = emptyList()
    private var clipboardPillEntry: ClipboardEntry? = null
    @Volatile private var inputViewVisible: Boolean = false
    private var lastHandledClipTs: Long = -1L
    @Volatile private var lastLocalCopyGuardSha: String = ""
    @Volatile private var lastLocalCopyGuardAt: Long = 0L
    private var recommendedRunMode: RunMode = RunMode.SMART_COLLABORATIVE
    @Volatile private var runMode: RunMode = RunMode.SMART_COLLABORATIVE
    private val privacyGuard = InputPrivacyGuard()
    private val mdnsLock = Any()
    private var activeMdnsHandle: MdnsPeerDiscovery.DiscoveryHandle? = null
    private var activeMdnsEpoch: ULong = 0uL
    private var mdnsCancelledEpoch: ULong = 0uL
    private var lastMdnsAttemptElapsed = 0L
    private var windowSecureApplied = false
    @Volatile private var lastAutoCrdtSyncElapsed = 0L
    private val autoCrdtSyncInFlight = AtomicBoolean(false)
    private val wifiLowLatencyLockGuard by lazy { WifiLowLatencyLockGuard.createSystem(this) }
    private var connectivityCallback: ConnectivityManager.NetworkCallback? = null
    private var screenStateReceiver: BroadcastReceiver? = null

    private var root: KeyboardRoot? = null

    private var preferredLang = Lang.ZH
    private var lang = Lang.ZH
    private var panel = Panel.LETTERS
    private var numberField = false
    private var shift = ShiftState.OFF
    private var lastShiftTap = 0L
    private var editSelecting = false
    private var expanded = false
    private var baseEnter = EnterSpec(null, KeyIcon.ENTER, accent = false)
    private var enterAction = EditorInfo.IME_ACTION_UNSPECIFIED
    private var enterIsAction = false
    private var halfPunct = false
    private var ruby = false
    private var traditionalOutput = false
    private var fuzzyInitials = false
    private var fuzzyFinals = false
    private var inlineComposingEnabled = true
    private val inlineComposing = InlineComposingTracker()
    private data class CustomPhraseSnapshot(
        val list: List<CustomPhrase>,
        val t9Index: Map<String, List<CustomPhrase>>,
    ) {
        companion object {
            val EMPTY = CustomPhraseSnapshot(emptyList(), emptyMap())
        }
    }

    @Volatile private var customPhraseSnapshot: CustomPhraseSnapshot = CustomPhraseSnapshot.EMPTY
    private val autoReplaceUndoBuffer = AutoReplaceUndoBuffer()
    private val composedUndoBuffer = ComposedUndoBuffer()
    private var lastEnglishSpaceAtElapsed = 0L

    private fun clearAllUndoBuffers() {
        autoReplaceUndoBuffer.clear()
        composedUndoBuffer.clear()
    }

    // Symbol panel
    private var family = SymbolFamily.SYMBOL
    private var symbolView = SymbolView.GRID
    private var pickerReturn = SymbolView.GRID
    private val sections = IntArray(SymbolFamily.entries.size)
    private var blockIndex = 0
    private val blockChars = HashMap<Int, List<String>>()
    private var codeChar: String? = null
    private val hexDigits = StringBuilder()
    private var pinyinUpper = false
    /** 🔍 on the emoji tabs: the letters compose pinyin and the candidates are emoji found by it. */
    private var emojiSearch = false
    /** Built once per visit, so a tap (which updates 最近) does not rebuild the grid under the finger. */
    private var symbolLayoutCache: KeyboardLayout? = null
    private val symbolTabs by lazy { SymbolData.CATEGORIES.filter { it.items.isNotEmpty() } }

    private val composing = StringBuilder()
    private val t9LockedSyllables = ArrayList<String>()
    private val t9LockedDigits = ArrayList<String>()
    private val t9Digits = StringBuilder()
    private var t9JustLocked = false
    private val t9ConstraintController = T9ConstraintController()
    private var collapsedRailTarget: CollapsedRailTarget = CollapsedRailTarget.Slot0Prefix
    private var expandedFocusSlot: Pair<Int, Int>? = null
    private var expandedSingleCharTab: Boolean = false
    private var expandedSingleCharPinyin: String? = null
    private var cachedSlotOptionsSlot: Pair<Int, Int>? = null
    private var cachedSlotOptions: List<Layouts.T9CollapsedSlotOption> = emptyList()
    private var inFlightSlotOptionsSlot: Pair<Int, Int>? = null
    private val slotOptionsSeq = AtomicLong(0L)
    private var t9Sidebar: List<String> = emptyList()
    private var t9SidebarConsumed: List<Int> = emptyList()
    private var t9SidebarKinds: List<T9SidebarKind> = emptyList()
    private var t9SidebarStale = false
    private var t9HasValidDecode = false
    private val t9DisplayState = T9DisplayState()
    private var zhT9 = false
    private val partialText = StringBuilder()
    private val partialPinyins = ArrayList<String>()
    private var normalizedPinyin = ""
    private var candidates: List<Cand> = emptyList()
    private var pendingRemoteCandidates: Triple<ULong, ULong, List<Cand>>? = null
    private var customMatches: List<CustomPhrase> = emptyList()
    private var extras: List<Cand> = emptyList()
    private var localMeta: Map<String, LocalMeta> = emptyMap()
    private var predictionCandidates: List<TopBar.Candidate> = emptyList()
    private var predictionGeneration: ULong = 0uL
    private var lastCommittedPrev2: String = ""
    private var lastCommittedPrev1: String = ""
    private var ownCommitPendingCount: Int = 0
    private var lastCommitTextLen: Int = 0
    private var lastCommitAtElapsed: Long = 0L

    private val isT9Active get() = zhT9 && lang == Lang.ZH && !isPassword && !emojiSearch

    private fun hasComposition(): Boolean =
        composing.isNotEmpty() || t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()

    private val epochCounter = AtomicLong(1L)
    private val epoch: ULong get() = epochCounter.get().toULong()
    private fun bumpEpoch(): ULong = epochCounter.incrementAndGet().toULong()
    @Volatile private var networkGen: Long = 0L
    private var generation: ULong = 0uL
    private val latencies = ArrayDeque<Long>()
    private var link = TopBar.LinkStatus("本机", TopBar.Tone.OFF)

    private val flushUserDataRunnable = Runnable {
        flushUserDataAsync()
    }

    private val retryCountdownRunnable: Runnable = object : Runnable {
        override fun run() {
            if (!inputViewVisible || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return
            val waitingRetry = activePeer == null && peerLinkStateCoordinator.phase == PeerLinkStateCoordinator.Phase.WAITING_RETRY
            val inBackoff = activePeer != null &&
                remoteRerankCoordinator.degradeState == RemoteRerankCoordinator.LinkDegradeState.BACKOFF
            if (!waitingRetry && !inBackoff) return
            refreshLink()
            renderTopBar(resetCandidateScroll = false)
            val stillCounting = (waitingRetry && peerLinkStateCoordinator.remainingRetrySeconds() > 0) ||
                (inBackoff && remoteRerankCoordinator.backoffRemainingMs(SystemClock.elapsedRealtime()) > 0L)
            if (stillCounting) {
                mainHandler.postDelayed(this, 1_000L)
            }
        }
    }

    private fun updateRetryCountdownTimer() {
        mainHandler.removeCallbacks(retryCountdownRunnable)
        if (!inputViewVisible || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return
        val needsTick = (activePeer == null &&
            peerLinkStateCoordinator.phase == PeerLinkStateCoordinator.Phase.WAITING_RETRY &&
            peerLinkStateCoordinator.remainingRetrySeconds() > 0) ||
            (activePeer != null &&
                remoteRerankCoordinator.degradeState == RemoteRerankCoordinator.LinkDegradeState.BACKOFF &&
                remoteRerankCoordinator.backoffRemainingMs(SystemClock.elapsedRealtime()) > 0L)
        if (needsTick) {
            mainHandler.postDelayed(retryCountdownRunnable, 1_000L)
        }
    }

    private val idleCutoffCoordinator: P2pIdleCutoffCoordinator by lazy {
        P2pIdleCutoffCoordinator(
            scheduler = object : PeerLinkStateCoordinator.RetryScheduler {
                override fun postDelayed(delayMs: Long, runnable: Runnable) {
                    mainHandler.postDelayed(runnable, delayMs)
                }

                override fun removeCallbacks(runnable: Runnable) {
                    mainHandler.removeCallbacks(runnable)
                }
            },
            hooks = object : P2pIdleCutoffCoordinator.Hooks {
                override fun isInputViewVisible(): Boolean = inputViewVisible

                override fun isCrdtSyncInFlight(): Boolean = autoCrdtSyncInFlight.get()

                override fun hasActivePeer(): Boolean = activePeer != null

                override fun notifyRustKeyboardShown(inputClass: InputFieldClass) {
                    val s = session ?: return
                    val capturedEpoch = epoch
                    submitSafe(p2pExecutor) {
                        if (capturedEpoch != epoch || isSensitiveInput || sensitiveP2pLifecycle.isScreenOff ||
                            runMode == RunMode.LOCAL_ONLY
                        ) {
                            return@submitSafe
                        }
                        runCatching { s.notifyKeyboardShown(inputClass) }
                    }
                }

                override fun notifyRustKeyboardHidden() {
                    val s = session ?: return
                    val capturedEpoch = epoch
                    submitSafe(p2pExecutor) {
                        if (capturedEpoch != epoch || inputViewVisible) return@submitSafe
                        runCatching { s.notifyKeyboardHidden() }
                    }
                }

                override fun tickRustIdleCutoff(onResult: (closed: Boolean) -> Unit) {
                    val s = session
                    if (s == null || p2pExecutor.isShutdown) {
                        onResult(false)
                        return
                    }
                    submitSafe(p2pExecutor) {
                        val closed = runCatching { s.tickP2pIdleCutoff() }.getOrDefault(false)
                        mainHandler.post { onResult(closed) }
                    }
                }

                override fun onIdleCutoffClosed() {
                    mainHandler.removeCallbacks(sleepRunnable)
                    wifiLowLatencyLockGuard.forceRelease()
                    mainHandler.removeCallbacks(retryCountdownRunnable)
                    cancelActiveMdns()
                    updateActivePeer(null)
                    peerLinkStateCoordinator.syncState()
                    refreshLink()
                    renderTopBar(resetCandidateScroll = false)
                }
            },
        )
    }

    private fun refreshLocalNetworkInterfacesOnExecutor(s: MobileImeSession) {
        if (isSensitiveInput || sensitiveP2pLifecycle.isScreenOff || runMode == RunMode.LOCAL_ONLY) return
        val ifaces = runCatching {
            LocalNetworkInterfaceCollector.collectFromConnectivityManager(applicationContext)
        }.getOrDefault(emptyList())
        runCatching { s.updateLocalNetworkInterfaces(ifaces) }
    }

    private fun refreshLocalNetworkInterfacesAsync() {
        val s = session ?: return
        if (isSensitiveInput || sensitiveP2pLifecycle.isScreenOff || runMode == RunMode.LOCAL_ONLY) return
        submitSafe(p2pExecutor) {
            refreshLocalNetworkInterfacesOnExecutor(s)
        }
    }

    private val sleepRunnable = Runnable {
        // Keyboard hidden for 30 s: release P2P sockets and timers so idle battery draw stays 0.
        wifiLowLatencyLockGuard.forceRelease()
        val hadActivePeer = activePeer != null
        val shouldReportSleep = hadActivePeer && !isSensitiveInput && runMode != RunMode.LOCAL_ONLY
        mainHandler.removeCallbacks(retryCountdownRunnable)
        networkReconnectCoordinator.onInputViewHidden()
        peerLinkStateCoordinator.onInputViewHidden()
        cancelActiveMdns()
        networkGen += 1L
        updateActivePeer(null)
        peerLinkStateCoordinator.syncState()
        val s = session ?: return@Runnable
        runCatching { s.cancelP2pWakeup() }
        submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
        if (shouldReportSleep) {
            dispatchLinkStateBeacon(s, state = "sleeping", channel = "", targetId = "", failReason = "", expectedEpoch = epoch, expectedGen = networkGen, expectedSeq = null)
        }
    }

    private val peerLinkStateCoordinator by lazy {
        PeerLinkStateCoordinator(
            scheduler = object : PeerLinkStateCoordinator.RetryScheduler {
                override fun postDelayed(delayMs: Long, runnable: Runnable) {
                    mainHandler.postDelayed(runnable, delayMs)
                }

                override fun removeCallbacks(runnable: Runnable) {
                    mainHandler.removeCallbacks(runnable)
                }
            },
            hooks = object : PeerLinkStateCoordinator.Hooks {
                override fun isInputViewVisible(): Boolean = inputViewVisible

                override fun isSensitiveInput(): Boolean = isSensitiveInput

                override fun isLocalOnlyMode(): Boolean = runMode == RunMode.LOCAL_ONLY

                override fun hasConfiguredPeer(): Boolean =
                    session?.let { s -> runCatching { s.hasConfiguredPeer() }.getOrDefault(false) } ?: false

                override fun hasActivePeer(): Boolean = activePeer != null

                override fun isRemoteBackoff(): Boolean =
                    remoteRerankCoordinator.degradeState == RemoteRerankCoordinator.LinkDegradeState.BACKOFF

                override fun cancelInFlightWakeupSync() {
                    runCatching { session?.cancelP2pWakeup() }
                }

                override fun dispatchWakeupAsync(seq: Long, force: Boolean) {
                    dispatchPeerWakeupOnExecutor(seq, force)
                }

                override fun dispatchBackoffReelectAsync() {
                    dispatchDriftReelectOnP2pExecutor(force = true)
                }

                override fun onStateChanged() {
                    updateRetryCountdownTimer()
                    refreshLink()
                    renderTopBar(resetCandidateScroll = false)
                }
            },
            clock = PeerLinkStateCoordinator.Clock { SystemClock.elapsedRealtime() },
        )
    }

    private val networkReconnectCoordinator by lazy {
        NetworkReconnectCoordinator(
            scheduler = object : NetworkReconnectCoordinator.DebounceScheduler {
                override fun postDelayed(delayMs: Long, runnable: Runnable) {
                    mainHandler.postDelayed(runnable, delayMs)
                }

                override fun removeCallbacks(runnable: Runnable) {
                    mainHandler.removeCallbacks(runnable)
                }
            },
            hooks = object : NetworkReconnectCoordinator.Hooks {
                override fun isInputViewVisible(): Boolean = inputViewVisible

                override fun isSensitiveInput(): Boolean = isSensitiveInput

                override fun isLocalOnlyMode(): Boolean = runMode == RunMode.LOCAL_ONLY

                override fun hasConfiguredPeer(): Boolean =
                    session?.let { s -> runCatching { s.hasConfiguredPeer() }.getOrDefault(false) } ?: false

                override fun currentEpoch(): ULong = epoch

                override fun cancelP2pWakeupSync() {
                    runCatching { session?.cancelP2pWakeup() }
                }

                override fun clearLatencySamples() {
                    latencies.clear()
                }

                override fun clearActivePeer() {
                    networkGen += 1L
                    updateActivePeer(null)
                    peerLinkStateCoordinator.onPeerLost(scheduleRetryIfVisible = false)
                }

                override fun refreshTopBar() {
                    refreshLink()
                    renderTopBar()
                }

                override fun runNotifyNetworkChangedAsync(onDoneOnMain: (executed: Boolean) -> Unit) {
                    val s = session
                    if (s == null || p2pExecutor.isShutdown) {
                        onDoneOnMain(false)
                        return
                    }
                    submitSafe(p2pExecutor) {
                        if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY) {
                            mainHandler.post { onDoneOnMain(false) }
                            return@submitSafe
                        }
                        runCatching { s.notifyNetworkChanged() }
                        mainHandler.post { onDoneOnMain(true) }
                    }
                }

                override fun triggerLazyPeerWakeup() {
                    this@CnimeInputMethodService.triggerLazyPeerWakeup()
                }
            },
        )
    }

    private val remoteRerankCoordinator: RemoteRerankCoordinator by lazy {
        RemoteRerankCoordinator(
            scheduler = object : RemoteRerankCoordinator.DebounceScheduler {
                override fun postDelayed(delayMs: Long, runnable: Runnable) {
                    mainHandler.postDelayed(runnable, delayMs)
                }

                override fun removeCallbacks(runnable: Runnable) {
                    mainHandler.removeCallbacks(runnable)
                }
            },
            clock = RemoteRerankCoordinator.Clock { SystemClock.elapsedRealtime() },
            hooks = object : RemoteRerankCoordinator.Hooks {
                override fun isSensitiveInput(): Boolean = isSensitiveInput

                override fun isLocalOnlyMode(): Boolean = runMode == RunMode.LOCAL_ONLY

                override fun isPeerReady(): Boolean = peerReady()

                override fun hasActivePeer(): Boolean = activePeer != null

                override fun currentEpoch(): ULong = epoch

                override fun currentInputClass(): InputFieldClass = fieldClass

                override fun cancelRemoteRerankSync() {
                    runCatching { session?.cancelRemoteRerank() }
                }

                override fun executeRerankAsync(
                    request: RemoteRerankCoordinator.RerankRequest,
                    onResultOnMain: (RemoteRerankCoordinator.RerankResponse?) -> Unit,
                ) {
                    val s = session
                    if (s == null || rerankExecutor.isShutdown) {
                        mainHandler.post { onResultOnMain(null) }
                        return
                    }
                    val netGen = networkGen
                    val peerGen = peerSessionGen
                    submitSafe(rerankExecutor) {
                        if (remoteRerankCoordinator.currentGeneration() != request.generation ||
                            request.epoch != epoch ||
                            isSensitiveInput ||
                            runMode == RunMode.LOCAL_ONLY
                        ) {
                            return@submitSafe
                        }
                        val started = SystemClock.elapsedRealtime()
                        val fused = runCatching {
                            s.requestRemoteRerankStable(
                                request.inputClass,
                                request.epoch,
                                request.generation,
                                request.normalizedPinyin,
                                request.leftContext,
                                request.localCandidates,
                                request.baseScores,
                                request.allowTop1Replace,
                                request.timeoutMs,
                            )
                        }.getOrNull()
                        val elapsed = SystemClock.elapsedRealtime() - started
                        drainHubUnauthorizedIfNeeded(s)
                        val latestPeer = runCatching { s.activePeerInfo() }.getOrNull()
                        val peerAlive = latestPeer != null || (fused != null && fused.usedRemote)
                        val resp = if (fused != null) {
                            RemoteRerankCoordinator.RerankResponse(
                                usedRemote = fused.usedRemote,
                                lockedFirst = fused.lockedFirst,
                                candidates = fused.candidates.map { c ->
                                    RemoteRerankCoordinator.RerankCandidateResult(
                                        text = c.text,
                                        fromRemote = c.fromRemote,
                                        isLowConfidence = c.isLowConfidence,
                                    )
                                },
                                elapsedMs = elapsed,
                                timedOut = fused.timedOut,
                                peerConnected = peerAlive,
                            )
                        } else {
                            RemoteRerankCoordinator.RerankResponse(
                                usedRemote = false,
                                lockedFirst = false,
                                candidates = emptyList(),
                                elapsedMs = elapsed,
                                timedOut = false,
                                peerConnected = peerAlive,
                            )
                        }
                        mainHandler.post {
                            if (netGen != networkGen || peerGen != peerSessionGen) return@post
                            if (latestPeer != null && !isSensitiveInput) {
                                syncActivePeerChannelIfPromoted(s, latestPeer, netGen)
                            } else if (!peerAlive && !isSensitiveInput && activePeer != null) {
                                updateActivePeer(null)
                            }
                            onResultOnMain(resp)
                        }
                    }
                }

                override fun onRemoteRerankApplied(
                    request: RemoteRerankCoordinator.RerankRequest,
                    response: RemoteRerankCoordinator.RerankResponse,
                ) {
                    onRemoteRerankSuccess(request, response)
                }

                override fun onPeerOffline() {
                    peerLinkStateCoordinator.onPeerLost(scheduleRetryIfVisible = true)
                }

                override fun onRemoteBackoff(consecutiveTimeouts: Int) {
                    updateRetryCountdownTimer()
                    refreshLink()
                    renderTopBar(resetCandidateScroll = false)
                }

                override fun triggerDriftReelectAsync() {
                    dispatchDriftReelectOnP2pExecutor(force = false)
                }
            },
            timeoutMs = REMOTE_TIMEOUT_MS,
        )
    }

    private val clearClipboardPillRunnable = Runnable {
        if (clipboardPillEntry != null) {
            clipboardPillEntry = null
            renderTopBar()
        }
    }

    private val pollIncomingClipboardRunnable = object : Runnable {
        override fun run() {
            if (!inputViewVisible || isSensitiveInput || !ImePrefs.clipboardSync(this@CnimeInputMethodService)) {
                return
            }
            val s = session
            if (s != null && peerReady()) {
                submitSafe(p2pExecutor) {
                    if (isSensitiveInput || !ImePrefs.clipboardSync(this@CnimeInputMethodService)) return@submitSafe
                    val items = runCatching { s.takeIncomingClipboardItems() }.getOrDefault(emptyList())
                    drainHubUnauthorizedIfNeeded(s)
                    for (item in items) {
                        handleIncomingRemoteClipboardItem(item)
                    }
                }
            }
            mainHandler.postDelayed(this, CLIPBOARD_POLL_INTERVAL_MS)
        }
    }

    private val fieldClass: InputFieldClass get() = privacyGuard.fieldClass
    private val noPersonalizedLearning: Boolean get() = privacyGuard.noPersonalizedLearning
    private val isPassword: Boolean get() = privacyGuard.isPassword
    private val isSensitiveInput: Boolean get() = privacyGuard.isSensitiveContext

    private fun cancelActiveMdns(cancelThroughEpoch: ULong = epoch) {
        val handleToCancel: MdnsPeerDiscovery.DiscoveryHandle?
        synchronized(mdnsLock) {
            if (cancelThroughEpoch > mdnsCancelledEpoch) {
                mdnsCancelledEpoch = cancelThroughEpoch
            }
            handleToCancel = activeMdnsHandle
            activeMdnsHandle = null
            activeMdnsEpoch = 0uL
        }
        handleToCancel?.cancel()
    }

    private fun resetMdnsCooldown() {
        synchronized(mdnsLock) {
            lastMdnsAttemptElapsed = 0L
        }
    }

    private fun syncWifiLowLatencyLock() {
        wifiLowLatencyLockGuard.updateState(
            inputViewVisible = inputViewVisible,
            isSensitiveInput = isSensitiveInput,
            isLocalOnlyMode = (runMode == RunMode.LOCAL_ONLY),
            activeChannel = activePeer?.channel,
        )
    }

    private val sensitiveP2pLifecycle: SensitiveP2pLifecycleCoordinator = SensitiveP2pLifecycleCoordinator(
        object : SensitiveP2pLifecycleCoordinator.Hooks {
            override fun setRustSensitiveInputContext(isSensitive: Boolean) {
                runCatching { session?.setSensitiveInputContext(isSensitive) }
            }

            override fun cutoffSensitiveP2p() {
                cutoffP2pAndClipboardForSensitive(epoch)
            }

            override fun onScreenOffSuspendP2p() {
                val curEpoch = bumpEpoch()
                inputViewVisible = false
                idleCutoffCoordinator.cancelPendingCheck()
                wifiLowLatencyLockGuard.forceRelease()
                mainHandler.removeCallbacks(sleepRunnable)
                mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
                mainHandler.removeCallbacks(retryCountdownRunnable)
                dismissClipboardPill()
                remoteRerankCoordinator.cancelPendingAndInFlight()
                networkReconnectCoordinator.onInputViewHidden()
                updateActivePeer(null)
                peerLinkStateCoordinator.onInputViewHidden()
                cancelActiveMdns(curEpoch)
                flushUserDataAsync()
                val s = session
                if (s != null) submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
            }
        },
    )

    private fun cutoffP2pAndClipboardForSensitive(curEpoch: ULong) {
        val s = session
        // Lock-free synchronous sensitive_epoch bump & neutral b"idle" cutoff BEFORE queuing sleepP2p.
        if (s != null) runCatching { s.setSensitiveInputContext(true) }
        idleCutoffCoordinator.cancelPendingCheck()
        wifiLowLatencyLockGuard.forceRelease()
        mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
        mainHandler.removeCallbacks(retryCountdownRunnable)
        dismissClipboardPill()
        t9ConstraintController.clear()
        collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
        expandedFocusSlot = null
        invalidateSlotOptionsCache()
        remoteRerankCoordinator.cancelPendingAndInFlight()
        networkReconnectCoordinator.onSensitiveCutoff()
        ImePrefs.lastPeerFailReason = ""
        updateActivePeer(null)
        peerLinkStateCoordinator.onSensitiveCutoff()
        cancelActiveMdns(curEpoch)
        if (s != null) submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
    }

    private fun flushPendingNetworkRebindIfNeeded() {
        if (networkReconnectCoordinator.isDestroyed || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return
        if (!networkReconnectCoordinator.consumePendingRebind()) return
        latencies.clear()
        networkGen += 1L
        updateActivePeer(null)
        val s = session
        if (s == null || p2pExecutor.isShutdown) {
            networkReconnectCoordinator.markPendingRebind()
            return
        }
        submitSafe(p2pExecutor) {
            if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY) {
                mainHandler.post { networkReconnectCoordinator.markPendingRebind() }
                return@submitSafe
            }
            refreshLocalNetworkInterfacesOnExecutor(s)
            runCatching { s.notifyNetworkChanged() }
        }
    }

    private fun syncWindowSecureFlag() {
        val shouldSecure = ClipboardSecurityPolicy.shouldSecureImeWindow(isPassword, panel == Panel.CLIPBOARD)
        if (shouldSecure == windowSecureApplied) return
        val w = window?.window ?: return
        runCatching {
            if (shouldSecure) {
                w.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            } else {
                w.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
            windowSecureApplied = shouldSecure
        }
    }

    private fun submitSafe(executor: ExecutorService, block: () -> Unit) {
        if (executor.isShutdown) return
        try {
            executor.execute(block)
        } catch (_: RejectedExecutionException) {
            // Service is shutting down; drop late async work cleanly.
        }
    }

    // ------------------------------------------------------------------ lifecycle

    override fun onCreate() {
        super.onCreate()
        RustlsInit.ensureInitialized(this)
        credentialsStore = KeystoreCredentialsStore(applicationContext)
        userDataStore = KeystoreUserDataStore(applicationContext)
        clipboardStore = KeystoreClipboardStore(applicationContext)
        ImePrefs.registerListener(this, prefsListener)
        halfPunct = ImePrefs.halfPunct(this)
        zhT9 = ImePrefs.zhLayout(this) == ImePrefs.ZH_LAYOUT_T9
        ruby = ImePrefs.ruby(this)
        traditionalOutput = ImePrefs.traditionalOutput(this)
        fuzzyInitials = ImePrefs.fuzzyInitials(this)
        fuzzyFinals = ImePrefs.fuzzyFinals(this)
        inlineComposingEnabled = ImePrefs.inlineComposing(this)
        val initialPhrases = ImePrefs.customPhrases(this)
        customPhraseSnapshot = CustomPhraseSnapshot(initialPhrases, CustomPhraseStore.buildT9Index(initialPhrases))
        family = ImePrefs.symbolFamily(this)
        for (f in SymbolFamily.entries) sections[f.ordinal] = ImePrefs.symbolSection(this, f)
        recommendedRunMode = runCatching { runStartupBenchmark().recommendedMode }.getOrDefault(RunMode.SMART_COLLABORATIVE)
        runMode = resolveEffectiveRunMode()
        session = runCatching { MobileImeSession(runMode) }
            .onFailure { Log.e(TAG, "engine init failed", it) }
            .getOrNull()
        val s = session
        if (s != null) {
            s.setTraditionalOutput(traditionalOutput)
            s.setFuzzyPinyin(fuzzyInitials, fuzzyFinals)
            runCatching {
                s.setSyncWatermarksPath(File(filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).absolutePath)
            }.onFailure { Log.w(TAG, "setSyncWatermarksPath failed", it) }
            val learningOn = ImePrefs.learning(this)
            submitSafe(userDataExecutor) {
                runCatching {
                    val saved = userDataStore.load()
                    if (saved != null) s.loadUserDataBytes(saved)
                    s.setLearningEnabled(learningOn)
                }.onFailure { Log.w(TAG, "user data load failed", it) }
                runCatching {
                    val luaFile = File(filesDir, USER_LUA_FILE)
                    if (luaFile.isFile) {
                        val script = luaFile.readText()
                        if (script.isNotBlank()) s.reloadLuaScript(script)
                    }
                }.onFailure { Log.w(TAG, "user lua load failed", it) }
            }
        }
        // Mapping ~55 MB of lexicon and language model takes a moment, so it stays off the thread
        // that draws the keyboard; the built-in starter words answer until it lands.
        // Only typing emoji index (and ruby readings when enabled) preload here; panel assets wait.
        submitSafe(lexiconLoader) {
            if (s != null) loadLexicon(s)
            runCatching {
                if (ImePrefs.pinyinSymbols(this)) EmojiData.preloadForTyping(this)
                if (ruby) PinyinTones.preload(this)
            }.onFailure { Log.w(TAG, "symbol data failed to load", it) }
        }
        if (s != null) {
            s.setClipboardSyncEnabled(ImePrefs.clipboardSync(this))
            runCatching { s.setTimezoneOffsetMinutes(TimeZone.getDefault().getOffset(System.currentTimeMillis()) / 60_000) }
            submitSafe(p2pExecutor) {
                applyP2pCredentialsFromDisk(s)
                refreshLocalNetworkInterfacesOnExecutor(s)
                mainHandler.post {
                    if (inputViewVisible && !isSensitiveInput) {
                        peerLinkStateCoordinator.onKeyboardShown()
                    } else {
                        peerLinkStateCoordinator.syncState()
                        refreshLink()
                        renderTopBar()
                    }
                }
            }
            registerNetworkChangeCallback()
        }
        registerScreenStateReceiver()
        registerClipboardMonitor()
        // Publish activeServiceRef only after stores, executors, and session are initialized.
        activeServiceRef = WeakReference(this)
    }

    private fun resolveEffectiveRunMode(): RunMode = when (ImePrefs.runModePref(this)) {
        ImePrefs.RUN_MODE_SMART -> RunMode.SMART_COLLABORATIVE
        ImePrefs.RUN_MODE_LOCAL -> RunMode.LOCAL_ONLY
        ImePrefs.RUN_MODE_GEEK -> RunMode.PC_GEEK
        else -> recommendedRunMode
    }

    private fun applyP2pCredentialsFromDisk(s: MobileImeSession) {
        val peerFile = File(filesDir, "p2p_peer_addr.txt")
        val credentials = runCatching { credentialsStore.load() }.getOrNull()
        try {
            val addr = if (peerFile.isFile) runCatching { peerFile.readText().trim() }.getOrNull().orEmpty() else ""
            val peersRes = if (credentials != null) runCatching { listTrustedPeers(credentials) } else null
            if (peersRes != null && NetProtocolV2Ui.isLegacyCredentialsError(peersRes.exceptionOrNull()?.message)) {
                Log.w(TAG, "P2P credentials require v2 re-pairing; clearing active P2P config")
                ImePrefs.lastPeerFailReason = ""
                s.clearP2pPeer()
                return
            }
            val hasHubOrPeers = credentials != null && (
                addr.isNotEmpty() ||
                    isHubAccountLinked(credentials) ||
                    peersRes?.getOrDefault(emptyList())?.isNotEmpty() == true
                )
            if (credentials != null && hasHubOrPeers) {
                runCatching { s.configureP2pPeer(credentials, addr) }
                    .onFailure {
                        Log.w(TAG, "P2P peer config failed", it)
                        s.clearP2pPeer()
                    }
            } else {
                s.clearP2pPeer()
            }
        } finally {
            credentials?.fill(0)
        }
    }

    private fun registerNetworkChangeCallback() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                mainHandler.post {
                    refreshLocalNetworkInterfacesAsync()
                    networkReconnectCoordinator.onNetworkAvailable()
                }
            }

            override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                mainHandler.post { refreshLocalNetworkInterfacesAsync() }
            }

            override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
                mainHandler.post { refreshLocalNetworkInterfacesAsync() }
            }

            override fun onLost(network: Network) {
                mainHandler.post {
                    refreshLocalNetworkInterfacesAsync()
                    networkReconnectCoordinator.onNetworkLost()
                }
            }
        }
        if (runCatching { cm.registerDefaultNetworkCallback(cb) }.isSuccess) {
            connectivityCallback = cb
        }
    }

    private fun registerScreenStateReceiver() {
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_SCREEN_ON)
        }
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                when (intent?.action) {
                    Intent.ACTION_SCREEN_OFF -> sensitiveP2pLifecycle.onScreenOff()
                    Intent.ACTION_SCREEN_ON -> sensitiveP2pLifecycle.onScreenOn()
                }
            }
        }
        val registered = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                @Suppress("DEPRECATION")
                registerReceiver(receiver, filter)
            }
        }.isSuccess
        if (registered) {
            screenStateReceiver = receiver
        }
        val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
        val interactive = runCatching { pm?.isInteractive }.getOrNull() ?: true
        sensitiveP2pLifecycle.syncInitialScreenInteractive(interactive)
    }

    private fun reloadP2pConfiguration() {
        val s = session ?: return
        submitSafe(p2pExecutor) {
            applyP2pCredentialsFromDisk(s)
            mainHandler.post {
                if (!isSensitiveInput) {
                    peerLinkStateCoordinator.requestWakeup(force = false)
                } else {
                    peerLinkStateCoordinator.onSensitiveCutoff()
                    refreshLink()
                    renderTopBar()
                }
            }
        }
    }

    override fun onDestroy() {
        if (activeServiceRef?.get() === this) activeServiceRef = null
        wifiLowLatencyLockGuard.forceRelease()
        idleCutoffCoordinator.onDestroy()
        remoteRerankCoordinator.onDestroy()
        networkReconnectCoordinator.onDestroy()
        peerLinkStateCoordinator.onDestroy()
        cancelActiveMdns()
        clipboardListener?.let { listener ->
            val cm = getSystemService(ClipboardManager::class.java)
            runCatching { cm?.removePrimaryClipChangedListener(listener) }
        }
        clipboardListener = null
        connectivityCallback?.let { cb ->
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            runCatching { cm?.unregisterNetworkCallback(cb) }
        }
        connectivityCallback = null
        screenStateReceiver?.let { receiver ->
            runCatching { unregisterReceiver(receiver) }
        }
        screenStateReceiver = null
        ImePrefs.unregisterListener(this, prefsListener)
        mainHandler.removeCallbacksAndMessages(null)
        flushUserDataAsync()
        userDataExecutor.shutdown()
        runCatching { userDataExecutor.awaitTermination(500, TimeUnit.MILLISECONDS) }
        decodeExecutor.shutdownNow()
        p2pExecutor.shutdownNow()
        beaconExecutor.shutdownNow()
        rerankExecutor.shutdownNow()
        lexiconLoader.shutdownNow()
        runCatching { decodeExecutor.awaitTermination(200, TimeUnit.MILLISECONDS) }
        runCatching { p2pExecutor.awaitTermination(200, TimeUnit.MILLISECONDS) }
        runCatching { beaconExecutor.awaitTermination(150, TimeUnit.MILLISECONDS) }
        runCatching { rerankExecutor.awaitTermination(200, TimeUnit.MILLISECONDS) }
        runCatching { lexiconLoader.awaitTermination(200, TimeUnit.MILLISECONDS) }
        val s = session
        session = null
        runCatching { s?.close() }
        super.onDestroy()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            val s = session ?: return
            submitSafe(lexiconLoader) { runCatching { s.trimMemory() } }
        }
    }

    /**
     * A lexicon dropped into filesDir (`lexicon.v5`, optional `hybrid-lm.bin`) wins, for trying data
     * without rebuilding; otherwise the copy shipped uncompressed in the APK is mapped in place.
     */
    private fun loadLexicon(s: MobileImeSession) {
        val started = SystemClock.elapsedRealtime()
        val override = File(filesDir, "lexicon.v5")
        runCatching {
            if (override.isFile) {
                val lm = File(filesDir, "hybrid-lm.bin")
                s.loadLexiconFiles(override.absolutePath, if (lm.isFile) lm.absolutePath else null)
                "filesDir"
            } else {
                assets.openFd(ASSET_LEXICON).use { lexicon ->
                    assets.openFd(ASSET_LM).use { lm ->
                        val lexPfd = ParcelFileDescriptor.dup(lexicon.fileDescriptor)
                        var lexFd = -1
                        var lmPfd: ParcelFileDescriptor? = null
                        var lmFd = -1
                        var transferred = false
                        try {
                            lmPfd = ParcelFileDescriptor.dup(lm.fileDescriptor)
                            lexFd = lexPfd.detachFd()
                            lmFd = lmPfd.detachFd()
                            transferred = true
                            s.loadLexiconFds(
                                lexFd, lexicon.startOffset.toULong(), lexicon.length.toULong(),
                                lmFd, lm.startOffset.toULong(), lm.length.toULong(),
                            )
                        } finally {
                            if (!transferred) {
                                if (lexFd >= 0) {
                                    runCatching { ParcelFileDescriptor.adoptFd(lexFd).close() }
                                } else {
                                    runCatching { lexPfd.close() }
                                }
                                if (lmFd >= 0) {
                                    runCatching { ParcelFileDescriptor.adoptFd(lmFd).close() }
                                } else {
                                    runCatching { lmPfd?.close() }
                                }
                            }
                        }
                    }
                }
                "apk"
            }
        }
            .onSuccess {
                Log.i(TAG, "lexicon ready from $it in ${SystemClock.elapsedRealtime() - started} ms")
                mainHandler.post { if (hasComposition()) updateComposition() }
            }
            .onFailure { Log.w(TAG, "lexicon load failed; using the built-in starter words", it) }
    }

    override fun onEvaluateFullscreenMode(): Boolean = false

    override fun onCreateInputView(): View {
        val r = KeyboardRoot(this, this, this, this, this)
        root = r
        r.setCompact(isLandscape())
        r.setHeightScale(KeyHeightPreset.factorFor(ImePrefs.heightPreset(this)))
        symbolLayoutCache = null
        applyTheme()
        syncWindowSecureFlag()
        render()
        return r
    }

    /**
     * Rotation: the framework may rebuild the input view (onCreateInputView picks the metrics then),
     * but when it keeps the old one, switch it between portrait and the compact landscape metrics here.
     */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        root?.setCompact(isLandscape())
        // Grids have more columns in landscape.
        symbolLayoutCache = null
        applyTheme()
        render()
        if (panel == Panel.SYMBOLS) scrollToSavedSection()
    }

    private fun isLandscape(): Boolean =
        resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE

    override fun onStartInput(attribute: EditorInfo?, restarting: Boolean) {
        super.onStartInput(attribute, restarting)
        bumpEpoch()
        privacyGuard.onInputStarted(attribute, SystemClock.elapsedRealtime(), System.currentTimeMillis())
        syncWindowSecureFlag()
        sensitiveP2pLifecycle.onInputContextChanged(isSensitiveInput, fieldClass)
        if (!isSensitiveInput) {
            syncWifiLowLatencyLock()
        }
    }

    override fun onFinishInput() {
        super.onFinishInput()
        privacyGuard.onFinishInput()
    }

    override fun onStartInputView(info: EditorInfo?, restarting: Boolean) {
        super.onStartInputView(info, restarting)
        inputViewVisible = true
        mainHandler.removeCallbacks(sleepRunnable)
        root?.cancelAllTouches()
        bumpEpoch()
        privacyGuard.onInputStarted(info, SystemClock.elapsedRealtime(), System.currentTimeMillis())
        inlineComposing.reset()
        clearComposition(clearInline = false)
        clearPrediction(clearChain = true)
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        if (isSensitiveInput) {
            dismissClipboardPill()
        }
        expanded = false
        editSelecting = false
        emojiSearch = false
        shift = ShiftState.OFF
        configureForEditor(info)
        applyTheme()
        syncWindowSecureFlag()
        if (!isSensitiveInput) {
            flushPendingNetworkRebindIfNeeded()
        }
        // The keyboard's slide-in (~150-300 ms) is the lazy wake-up window for 1-RTT PQC prewarm.
        // SAFE-001: entering a Password/Incognito field or screen-off cancels mDNS and cuts P2P with b"idle".
        val allowPrewarm = sensitiveP2pLifecycle.onInputViewShown(isSensitiveInput, fieldClass)
        if (!allowPrewarm) {
            idleCutoffCoordinator.cancelPendingCheck()
            refreshLink()
            refreshAutoCaps()
            render()
        } else {
            syncWifiLowLatencyLock()
            idleCutoffCoordinator.onKeyboardShown(fieldClass)
            peerLinkStateCoordinator.onKeyboardShown()
            refreshLink()
            refreshAutoCaps()
            render()
            if (ImePrefs.clipboardSync(this)) scheduleClipboardPoll()
        }
    }

    override fun onFinishInputView(finishingInput: Boolean) {
        super.onFinishInputView(finishingInput)
        val wasSensitive = isSensitiveInput
        inputViewVisible = false
        wifiLowLatencyLockGuard.forceRelease()
        // NEVER reset fieldClass or noPersonalizedLearning here; sticky sensitivity remains active
        // until onStartInput / onStartInputView explicitly binds a non-password, non-incognito editor.
        privacyGuard.onFinishInputView(finishingInput)
        networkReconnectCoordinator.onInputViewHidden()
        peerLinkStateCoordinator.onInputViewHidden()
        mainHandler.removeCallbacks(retryCountdownRunnable)
        mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
        dismissClipboardPill()
        if (inlineComposing.active) {
            runCatching { currentInputConnection?.finishComposingText() }
            inlineComposing.reset()
        }
        clearComposition(clearInline = false)
        clearPrediction(clearChain = true)
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        expanded = false
        root?.cancelAllTouches()
        mainHandler.removeCallbacks(flushUserDataRunnable)
        flushUserDataAsync()
        val s = session
        if (!wasSensitive &&
            runMode != RunMode.LOCAL_ONLY &&
            s != null &&
            PeerChannelLabels.isDirectChannel(activePeer?.channel) &&
            s.hasConfiguredPeer()
        ) {
            val now = SystemClock.elapsedRealtime()
            val lastSync = lastAutoCrdtSyncElapsed
            if ((lastSync == 0L || now - lastSync >= CRDT_AUTO_SYNC_INTERVAL_MS) &&
                !p2pExecutor.isShutdown &&
                autoCrdtSyncInFlight.compareAndSet(false, true)
            ) {
                val submitted = try {
                    p2pExecutor.execute {
                        try {
                            if (isSensitiveInput || sensitiveP2pLifecycle.isScreenOff || runMode == RunMode.LOCAL_ONLY) {
                                return@execute
                            }
                            val outcome = runCatching {
                                CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
                                    hasDirty = { s.hasDirtyUserData() },
                                    exportSnapshot = {
                                        val snap = s.exportUserDataSnapshot()
                                        snap.seq to snap.bytes
                                    },
                                    saveEncryptedSnapshot = { bytes ->
                                        saveUserDataOnExecutorSync(bytes)
                                    },
                                    markSaved = { seq ->
                                        s.markUserDataSaved(seq)
                                    },
                                    runSync = {
                                        val res = s.syncUserDataAutoDirectOnly()
                                        drainHubUnauthorizedIfNeeded(s)
                                        res
                                    },
                                    didSyncChange = { it == AutoCrdtSyncOutcomeFfi.SYNCED_CHANGED },
                                )
                            }.getOrNull()
                            when (outcome) {
                                AutoCrdtSyncOutcomeFfi.SYNCED_CHANGED,
                                AutoCrdtSyncOutcomeFfi.SYNCED_UNCHANGED,
                                -> lastAutoCrdtSyncElapsed = SystemClock.elapsedRealtime()
                                AutoCrdtSyncOutcomeFfi.SKIPPED_NOT_DIRECT, null -> Unit
                            }
                        } finally {
                            autoCrdtSyncInFlight.set(false)
                        }
                    }
                    true
                } catch (_: RejectedExecutionException) {
                    false
                }
                if (!submitted) {
                    autoCrdtSyncInFlight.set(false)
                }
            }
        }
        mainHandler.removeCallbacks(sleepRunnable)
        if (!wasSensitive && !sensitiveP2pLifecycle.isScreenOff && runMode != RunMode.LOCAL_ONLY) {
            idleCutoffCoordinator.onKeyboardHidden()
        }
        mainHandler.postDelayed(sleepRunnable, SLEEP_TIMEOUT_MS)
    }

    override fun onUpdateSelection(
        oldSelStart: Int,
        oldSelEnd: Int,
        newSelStart: Int,
        newSelEnd: Int,
        candidatesStart: Int,
        candidatesEnd: Int,
    ) {
        super.onUpdateSelection(oldSelStart, oldSelEnd, newSelStart, newSelEnd, candidatesStart, candidatesEnd)
        if (inlineComposing.active) {
            val now = SystemClock.elapsedRealtime()
            if (inlineComposing.shouldAbortOnSelectionUpdate(
                    oldSelStart,
                    oldSelEnd,
                    newSelStart,
                    newSelEnd,
                    candidatesStart,
                    candidatesEnd,
                    now,
                )
            ) {
                runCatching { currentInputConnection?.finishComposingText() }
                inlineComposing.reset()
                clearComposition(clearInline = false)
                expanded = false
                render()
            }
            refreshAutoCaps()
            return
        }
        if (ownCommitPendingCount > 0 && newSelStart == newSelEnd &&
            (newSelStart - oldSelStart == lastCommitTextLen || SystemClock.elapsedRealtime() - lastCommitAtElapsed < 250L)
        ) {
            ownCommitPendingCount -= 1
        } else {
            clearAllUndoBuffers()
            lastEnglishSpaceAtElapsed = 0L
            if (predictionCandidates.isNotEmpty() || lastCommittedPrev1.isNotEmpty()) {
                clearPrediction(clearChain = true)
                renderTopBar()
            }
        }
        refreshAutoCaps()
    }

    /**
     * English letters start a sentence in capitals when the field asks for it (CAP_SENTENCES and
     * friends), the way the platform keyboards do. Caps lock and Chinese are left alone.
     */
    private fun refreshAutoCaps() {
        if (lang != Lang.EN || isPassword || panel != Panel.LETTERS || shift == ShiftState.LOCKED) return
        val info = currentInputEditorInfo ?: return
        val ic = currentInputConnection ?: return
        val wanted = runCatching { ic.getCursorCapsMode(info.inputType) != 0 }.getOrDefault(false)
        val next = if (wanted) ShiftState.ON else ShiftState.OFF
        if (next != shift) {
            shift = next
            render()
        }
    }

    private fun configureForEditor(info: EditorInfo?) {
        val type = info?.inputType ?: InputType.TYPE_CLASS_TEXT
        val cls = type and InputType.TYPE_MASK_CLASS
        val variation = type and InputType.TYPE_MASK_VARIATION
        numberField = cls == InputType.TYPE_CLASS_NUMBER ||
            cls == InputType.TYPE_CLASS_PHONE ||
            cls == InputType.TYPE_CLASS_DATETIME
        panel = if (numberField) Panel.NUMPAD else Panel.LETTERS
        val options = info?.imeOptions ?: 0
        val asciiOnly = isPassword ||
            (cls == InputType.TYPE_CLASS_TEXT && variation in ASCII_VARIATIONS) ||
            (options and EditorInfo.IME_FLAG_FORCE_ASCII) != 0
        lang = if (asciiOnly) Lang.EN else preferredLang

        enterAction = options and EditorInfo.IME_MASK_ACTION
        val label = when (enterAction) {
            EditorInfo.IME_ACTION_GO -> "前往"
            EditorInfo.IME_ACTION_SEARCH -> "搜索"
            EditorInfo.IME_ACTION_SEND -> "发送"
            EditorInfo.IME_ACTION_NEXT -> "下一项"
            EditorInfo.IME_ACTION_DONE -> "完成"
            EditorInfo.IME_ACTION_PREVIOUS -> "上一项"
            else -> null
        }
        enterIsAction = label != null && (options and EditorInfo.IME_FLAG_NO_ENTER_ACTION) == 0
        baseEnter = if (enterIsAction) EnterSpec(label, null, accent = true) else EnterSpec(null, KeyIcon.ENTER, accent = false)
    }

    // ------------------------------------------------------------------ theme and rendering

    private fun applyTheme() {
        val dark = when (ImePrefs.themeMode(this)) {
            ImePrefs.THEME_LIGHT -> false
            ImePrefs.THEME_DARK -> true
            else -> (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        }
        val theme = Skins.of(ImePrefs.skin(this), dark)
        root?.applyTheme(theme)
        colorNavigationBar(theme)
    }

    @Suppress("DEPRECATION")
    private fun colorNavigationBar(theme: KeyboardTheme) {
        val w = window?.window ?: return
        runCatching {
            w.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
            w.navigationBarColor = theme.board
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                w.insetsController?.setSystemBarsAppearance(
                    if (theme.dark) 0 else WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
                    WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS,
                )
            } else {
                val decor = w.decorView
                decor.systemUiVisibility = if (theme.dark) {
                    decor.systemUiVisibility and View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR.inv()
                } else {
                    decor.systemUiVisibility or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
                }
            }
        }
    }

    private fun render(resetCandidateScroll: Boolean = true) {
        syncWindowSecureFlag()
        val r = root ?: return
        if (panel == Panel.CLIPBOARD && !isPassword) {
            expanded = false
            r.showClipboardPanel(clipboardEntries)
        } else if (expanded && hasComposition()) {
            if (isT9Active) {
                r.showT9Panel(buildExpandedT9State(), resetScroll = resetCandidateScroll)
            } else {
                r.showPanel(candidateItems(includeLowConfidence = true), candidateRuby(), resetScroll = resetCandidateScroll)
            }
        } else {
            expanded = false
            r.showKeys(currentLayout())
        }
        renderTopBar(resetCandidateScroll = resetCandidateScroll)
    }

    private fun currentLayout(): KeyboardLayout {
        val enter = if (hasComposition()) EnterSpec("确定", null, accent = false) else baseEnter
        return when (panel) {
            Panel.NUMPAD -> Layouts.numberPad(enter)
            Panel.NUMBERS -> Layouts.numbersForMode(enter, isT9Active)
            Panel.SYMBOLS -> symbolLayout()
            Panel.EDIT -> Layouts.edit(editSelecting, enter)
            Panel.CLIPBOARD -> Layouts.chinese(enter, halfPunct)
            Panel.LETTERS -> when {
                isPassword -> Layouts.password(shift, enter)
                isT9Active -> Layouts.chineseT9(
                    enter,
                    halfPunct,
                    hasComposition(),
                    t9Sidebar,
                    t9SidebarConsumed,
                    t9SidebarKinds,
                    slotRail = collapsedT9SlotRail(),
                )
                lang == Lang.ZH || emojiSearch -> Layouts.chinese(enter, halfPunct)
                else -> Layouts.english(shift, enter, SymbolData.ACCENTS)
            }
        }
    }

    private fun lockedT9ForTopBar(): List<String> =
        if (isT9Active && t9LockedSyllables.isNotEmpty()) t9LockedSyllables.toList() else emptyList()

    private fun currentT9PillSlots(): List<T9PillSlot> {
        if (!isT9Active || !hasComposition()) return emptyList()
        val exactSpans = candidates
            .asSequence()
            .filter { !it.extra && !it.isTailCompletion && it.consumed == 0 && it.syllableSpans.any { s -> s.isUnlockedSpan } }
            .map { it.syllableSpans }
            .toList()
            .ifEmpty {
                candidates
                    .asSequence()
                    .filter { !it.extra && it.consumed == 0 && it.syllableSpans.any { s -> s.isUnlockedSpan } }
                    .map { it.syllableSpans }
                    .take(1)
                    .toList()
            }
        return T9ConstraintController.buildPillSlots(
            lockedCount = t9LockedSyllables.size,
            exactSentenceSpansList = exactSpans,
            activeConstraints = t9ConstraintController.activeConstraints,
        )
    }

    private fun invalidateSlotOptionsCache() {
        cachedSlotOptionsSlot = null
        cachedSlotOptions = emptyList()
        inFlightSlotOptionsSlot = null
        slotOptionsSeq.incrementAndGet()
    }

    private fun currentFocusSlotPair(): Pair<Int, Int>? = when {
        !isT9Active || !hasComposition() -> null
        expanded -> expandedFocusSlot
        else -> (collapsedRailTarget as? CollapsedRailTarget.SlotInterval)?.let { it.startDigit to it.endDigit }
    }

    private fun activeFocusSlotPair(pills: List<T9PillSlot>): Pair<Int, Int>? {
        if (pills.isEmpty()) return null
        if (expanded) {
            val reconciled = T9ConstraintController.reconcileFocusSlot(
                previous = expandedFocusSlot,
                pills = pills,
                fallbackToDefault = true,
            ) ?: return null
            val pair = reconciled.startDigit to reconciled.endDigit
            expandedFocusSlot = pair
            if (cachedSlotOptionsSlot != pair && inFlightSlotOptionsSlot != pair) {
                querySlotOptionsAsync(pair.first, pair.second)
            }
            return pair
        }
        val reconciledRail = T9ConstraintController.reconcileCollapsedRailTarget(collapsedRailTarget, pills)
        collapsedRailTarget = reconciledRail
        val target = reconciledRail as? CollapsedRailTarget.SlotInterval ?: return null
        val pair = target.startDigit to target.endDigit
        if (cachedSlotOptionsSlot != pair && inFlightSlotOptionsSlot != pair) {
            querySlotOptionsAsync(pair.first, pair.second)
        }
        return pair
    }

    private fun topBarT9Pills(): Pair<List<TopBar.T9SyllablePill>, String> {
        val slots = currentT9PillSlots()
        if (slots.isEmpty()) return emptyList<TopBar.T9SyllablePill>() to ""
        val focus = activeFocusSlotPair(slots)
        val uiPills = slots.map { s ->
            TopBar.T9SyllablePill(
                startDigit = s.startDigit,
                endDigit = s.endDigit,
                syllable = s.syllable,
                slotOrdinal = s.slotOrdinal,
                isLocked = s.isLocked,
                isAmbiguous = s.isAmbiguous,
                isFocused = focus != null && focus.first == s.startDigit && focus.second == s.endDigit,
            )
        }
        val coveredPureDigits = slots.maxOf { it.endDigit }
        val pureTotal = T9ConstraintController.countPureT9Digits(t9Digits)
        val trailing = if (pureTotal > coveredPureDigits) {
            val sb = StringBuilder(pureTotal - coveredPureDigits)
            var seen = 0
            for (i in 0 until t9Digits.length) {
                val ch = t9Digits[i]
                if (ch in '2'..'9') {
                    if (seen >= coveredPureDigits) sb.append(ch)
                    seen++
                }
            }
            sb.toString()
        } else {
            ""
        }
        return uiPills to trailing
    }

    private fun buildSlotOptionsFallback(startDigit: Int, endDigit: Int): List<Layouts.T9CollapsedSlotOption> {
        val same = LinkedHashMap<String, Layouts.T9CollapsedSlotOption>()
        val cross = LinkedHashMap<String, Layouts.T9CollapsedSlotOption>()
        for (c in candidates) {
            if (c.extra || c.consumed != 0) continue
            for (sp in c.syllableSpans) {
                if (!sp.isUnlockedSpan || sp.startDigit != startDigit) continue
                val key = "${sp.startDigit}:${sp.endDigit}:${sp.syllable.lowercase()}"
                if (sp.endDigit == endDigit) {
                    same.putIfAbsent(
                        key,
                        Layouts.T9CollapsedSlotOption(sp.startDigit, sp.endDigit, sp.syllable, isCrossBoundary = false),
                    )
                } else {
                    cross.putIfAbsent(
                        key,
                        Layouts.T9CollapsedSlotOption(sp.startDigit, sp.endDigit, sp.syllable, isCrossBoundary = true),
                    )
                }
            }
        }
        // Ensure any active constraint at this interval stays visible in the fallback list.
        t9ConstraintController.constraintForInterval(startDigit, endDigit)?.let { c ->
            val key = "${c.startDigit}:${c.endDigit}:${c.syllable.lowercase()}"
            val isCross = c.endDigit != endDigit
            val targetMap = if (isCross) cross else same
            targetMap.putIfAbsent(
                key,
                Layouts.T9CollapsedSlotOption(c.startDigit, c.endDigit, c.syllable, isCrossBoundary = isCross),
            )
        }
        return same.values.toList() + cross.values.toList()
    }

    private fun currentSlotOptionsFor(startDigit: Int, endDigit: Int): List<Layouts.T9CollapsedSlotOption> {
        val cachedSlot = cachedSlotOptionsSlot
        if (cachedSlot != null && cachedSlot.first == startDigit && cachedSlot.second == endDigit && cachedSlotOptions.isNotEmpty()) {
            return cachedSlotOptions
        }
        return buildSlotOptionsFallback(startDigit, endDigit)
    }

    private fun querySlotOptionsAsync(startDigit: Int, endDigit: Int) {
        val s = session ?: return
        if (!isT9Active || !hasComposition() || endDigit <= startDigit) return
        val seq = slotOptionsSeq.incrementAndGet()
        val curEpoch = epoch
        val targetSlot = startDigit to endDigit
        inFlightSlotOptionsSlot = targetSlot
        val lockedCopy = t9LockedSyllables.toList()
        val digitsCopy = t9Digits.toString()
        val ffiConstraints = t9ConstraintController.activeConstraints.map {
            FfiT9SlotConstraint(it.startDigit.toUInt(), it.endDigit.toUInt(), it.syllable)
        }
        submitSafe(decodeExecutor) {
            if (seq != slotOptionsSeq.get() || curEpoch != epoch) {
                mainHandler.post { if (inFlightSlotOptionsSlot == targetSlot) inFlightSlotOptionsSlot = null }
                return@submitSafe
            }
            val opts = runCatching {
                s.queryT9SlotOptions(lockedCopy, digitsCopy, ffiConstraints, startDigit.toUInt(), endDigit.toUInt())
            }.getOrNull()
            if (opts == null) {
                mainHandler.post { if (inFlightSlotOptionsSlot == targetSlot) inFlightSlotOptionsSlot = null }
                return@submitSafe
            }
            val mapped = opts.map {
                Layouts.T9CollapsedSlotOption(
                    startDigit = it.startDigit.toInt(),
                    endDigit = it.endDigit.toInt(),
                    syllable = it.syllable,
                    isCrossBoundary = it.isCrossBoundary,
                )
            }
            mainHandler.post {
                if (inFlightSlotOptionsSlot == targetSlot) inFlightSlotOptionsSlot = null
                if (seq != slotOptionsSeq.get() || curEpoch != epoch || !hasComposition() || !isT9Active) return@post
                cachedSlotOptionsSlot = targetSlot
                cachedSlotOptions = mapped
                if (expanded) {
                    if (root?.panel?.isInteracting != true) {
                        root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
                    }
                } else if (collapsedRailTarget is CollapsedRailTarget.SlotInterval) {
                    root?.showKeys(currentLayout())
                }
            }
        }
    }

    private fun collapsedT9SlotRail(): Layouts.T9CollapsedSlotRail? {
        if (!isT9Active || !hasComposition()) return null
        val slots = currentT9PillSlots()
        if (slots.isNotEmpty()) {
            collapsedRailTarget = T9ConstraintController.reconcileCollapsedRailTarget(collapsedRailTarget, slots)
        }
        val target = collapsedRailTarget as? CollapsedRailTarget.SlotInterval ?: return null
        val pureCount = T9ConstraintController.countPureT9Digits(t9Digits)
        if (target.startDigit < 0 || target.endDigit > pureCount || target.endDigit <= target.startDigit) {
            collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
            return null
        }
        val matchingSlot = slots.firstOrNull { it.startDigit == target.startDigit && it.endDigit == target.endDigit }
        val activeConstraint = t9ConstraintController.constraintForInterval(target.startDigit, target.endDigit)
        val targetPair = target.startDigit to target.endDigit
        if (cachedSlotOptionsSlot != targetPair && inFlightSlotOptionsSlot != targetPair) {
            querySlotOptionsAsync(target.startDigit, target.endDigit)
        }
        val options = currentSlotOptionsFor(target.startDigit, target.endDigit)
        return Layouts.T9CollapsedSlotRail(
            startDigit = target.startDigit,
            endDigit = target.endDigit,
            slotOrdinal = matchingSlot?.slotOrdinal ?: target.slotOrdinal,
            options = options,
            activeSyllable = activeConstraint?.syllable,
            leadSyllable = matchingSlot?.syllable,
        )
    }

    private fun buildExpandedT9State(): CandidatePanel.T9ExpandedState {
        val slots = currentT9PillSlots()
        val focusPair = activeFocusSlotPair(slots)
        val focusSlot = focusPair?.let { (s, e) ->
            slots.firstOrNull { it.startDigit == s && it.endDigit == e }
        } ?: slots.firstOrNull()
        val slotStart = focusSlot?.startDigit ?: 0
        val slotEnd = focusSlot?.endDigit ?: T9ConstraintController.countPureT9Digits(t9Digits).coerceAtLeast(0)
        val slotOrdinal = focusSlot?.slotOrdinal ?: (t9LockedSyllables.size + 1)
        val activeConstraint = if (slotEnd > slotStart) {
            t9ConstraintController.constraintForInterval(slotStart, slotEnd)
        } else {
            null
        }
        val slotOptions = if (slotEnd > slotStart) {
            currentSlotOptionsFor(slotStart, slotEnd)
        } else {
            emptyList()
        }
        val activeConstraints = t9ConstraintController.activeConstraints
        val rubyList = candidateRuby()
        val inputs = ArrayList<ExpandedT9CandidateInput>(candidates.size)
        for ((idx, c) in candidates.withIndex()) {
            // Filter prefixes that conflict with active slot constraints.
            if (activeConstraints.isNotEmpty() && c.consumed > 0 && !c.extra && c.syllableSpans.isNotEmpty()) {
                val ok = T9ConstraintController.spansCompatibleWithConstraints(
                    spans = c.syllableSpans,
                    constraints = activeConstraints,
                    requireCoverAll = false,
                )
                if (!ok) continue
            }
            inputs += ExpandedT9CandidateInput(
                candidate = TopBar.Candidate(
                    text = c.text,
                    fromPc = c.fromPc,
                    emoji = c.extra && !c.custom && EmojiData.itemOf(c.text) != null,
                    isTailCompletion = c.isTailCompletion,
                    isLowConfidence = c.isLowConfidence,
                    sourceIndex = idx,
                ),
                consumed = c.consumed,
                pinyin = c.pinyin,
                extra = c.extra,
                ruby = rubyList?.getOrNull(idx),
            )
        }
        val partitions = ExpandedT9Partitioner.partition(inputs)
        if (expandedSingleCharTab && partitions.singleChars.isEmpty()) {
            expandedSingleCharTab = false
            expandedSingleCharPinyin = null
        }
        if (expandedSingleCharPinyin != null &&
            partitions.singleCharPinyins.none { it.equals(expandedSingleCharPinyin, ignoreCase = true) }
        ) {
            expandedSingleCharPinyin = null
        }
        return CandidatePanel.T9ExpandedState(
            slotStartDigit = slotStart,
            slotEndDigit = slotEnd,
            slotOrdinal = slotOrdinal,
            slotOptions = slotOptions,
            activeSlotSyllable = activeConstraint?.syllable,
            leadSlotSyllable = focusSlot?.syllable,
            singleCharTab = expandedSingleCharTab,
            selectedSingleCharPinyin = expandedSingleCharPinyin,
            partitions = partitions,
        )
    }

    private fun renderTopBar(resetCandidateScroll: Boolean = true) {
        val bar = root?.topBar ?: return
        val (pills, trailingDigits) = if (isT9Active && hasComposition()) topBarT9Pills() else emptyList<TopBar.T9SyllablePill>() to ""
        when {
            isPassword -> bar.showPrivacy()
            panel == Panel.SYMBOLS -> renderSymbolBar(bar)
            emojiSearch && expanded && hasComposition() -> bar.showExpandedHead(pinyinDisplay(), searchStatus(), ruby = false)
            emojiSearch -> bar.showComposing(
                if (!hasComposition()) "打拼音找表情，按「符号」回表情" else pinyinDisplay(),
                candidateItems(includeLowConfidence = true),
                searchStatus(),
                resetScroll = resetCandidateScroll,
            )
            hasComposition() && expanded -> bar.showExpandedHead(
                pinyinDisplay(),
                link,
                ruby,
                lockedSyllables = lockedT9ForTopBar(),
                syllablePills = pills,
                trailingDigitsText = trailingDigits,
            )
            hasComposition() -> bar.showComposing(
                pinyinDisplay(),
                candidateItems(includeLowConfidence = false),
                link,
                resetScroll = resetCandidateScroll,
                lockedSyllables = lockedT9ForTopBar(),
                syllablePills = pills,
                trailingDigitsText = trailingDigits,
            )
            clipboardPillEntry != null && panel != Panel.CLIPBOARD ->
                bar.showClipboardPill(formatClipboardPill(clipboardPillEntry!!))
            predictionCandidates.isNotEmpty() && panel == Panel.LETTERS && lang == Lang.ZH ->
                bar.showPredictions(predictionCandidates)
            else -> bar.showToolbar(
                link,
                halfPunct,
                if ((panel == Panel.LETTERS || panel == Panel.NUMBERS) && lang == Lang.ZH) zhT9 else null,
                traditionalOutput,
                when (panel) {
                    Panel.CLIPBOARD -> TopBar.ToolbarAction.CLIPBOARD
                    Panel.EDIT -> TopBar.ToolbarAction.EDIT
                    else -> null
                },
            )
        }
    }

    /**
     * Fast-path preedit refresh used on keystrokes while async decode is running: updates the
     * optimistic pinyin line, locked T9 chips, and status badge WITHOUT rebuilding `candRow`
     * with stale candidates from the previous keystroke.
     */
    private fun renderTopBarPreeditOnly() {
        val bar = root?.topBar ?: return
        val (pills, trailingDigits) = if (isT9Active && hasComposition()) topBarT9Pills() else emptyList<TopBar.T9SyllablePill>() to ""
        when {
            isPassword -> bar.showPrivacy()
            panel == Panel.SYMBOLS -> renderSymbolBar(bar)
            emojiSearch && expanded && hasComposition() -> bar.showExpandedHead(pinyinDisplay(), searchStatus(), ruby = false)
            emojiSearch -> bar.updateComposingPreedit(
                if (!hasComposition()) "打拼音找表情，按「符号」回表情" else pinyinDisplay(),
                searchStatus(),
            )
            hasComposition() && expanded -> bar.showExpandedHead(
                pinyinDisplay(),
                link,
                ruby,
                lockedSyllables = lockedT9ForTopBar(),
                syllablePills = pills,
                trailingDigitsText = trailingDigits,
            )
            hasComposition() -> bar.updateComposingPreedit(
                pinyinDisplay(),
                link,
                lockedSyllables = lockedT9ForTopBar(),
                syllablePills = pills,
                trailingDigitsText = trailingDigits,
            )
            else -> renderTopBar()
        }
    }

    private fun candidateItems(includeLowConfidence: Boolean = true): List<TopBar.Candidate> {
        val out = ArrayList<TopBar.Candidate>(candidates.size)
        for ((idx, c) in candidates.withIndex()) {
            if (!includeLowConfidence && idx > 0 && c.isLowConfidence) continue
            out += TopBar.Candidate(
                text = c.text,
                fromPc = c.fromPc,
                emoji = c.extra && !c.custom && EmojiData.itemOf(c.text) != null,
                isTailCompletion = c.isTailCompletion,
                isLowConfidence = c.isLowConfidence,
                sourceIndex = idx,
            )
        }
        return out
    }

    /** Tone-marked pinyin under each expanded candidate while 注音 is on (中国 → zhōng guó). */
    private fun candidateRuby(): List<String?>? {
        if (!ruby) return null
        return candidates.map { c ->
            if (c.extra) {
                null
            } else {
                val syl = syllablesFor(c)
                val direct = PinyinTones.pinyin(this, c.text, syl)
                val resolved = direct ?: if (traditionalOutput) {
                    runCatching { convertScriptToSimplified(c.text) }
                        .getOrNull()
                        ?.let { simp -> PinyinTones.pinyin(this, simp, syl) }
                } else {
                    null
                }
                resolved?.joinToString(" ")
            }
        }
    }

    private fun syllablesFor(c: Cand): List<String> =
        c.pinyin.ifEmpty { normalizedPinyin }.trim().split(' ').filter { it.isNotEmpty() }

    /** The pinyin as the engine split it (`ta'zai'shi`), or optimistic T9 display while decode runs. */
    private fun pinyinDisplay(): String {
        if (isT9Active || t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()) {
            return t9DisplayState.displayFor(t9LockedSyllables, t9Digits.toString())
        }
        val raw = composing.toString()
        val letters = raw.count { it != '\'' }
        val norm = normalizedPinyin.trim()
        if (norm.isNotEmpty() && norm.count { it != ' ' } == letters) return norm.replace(' ', '\'')
        return raw
    }

    private fun rawT9Fallback(): String =
        T9DisplayState.formatRaw(t9LockedSyllables, t9Digits.toString())

    /** Commits decoded T9 letters on Enter/Lang switch when valid, else falls back to raw digits. */
    private fun t9CommitRawText(): String {
        if (t9HasValidDecode) {
            val py = pinyinDisplay().replace("'", "")
            if (py.any { it in 'a'..'z' }) return py
        }
        return rawT9Fallback().replace("'", "")
    }

    // ------------------------------------------------------------------ composing

    private fun inlineComposingAllowed(): Boolean =
        inlineComposingEnabled && !isPassword && !emojiSearch && panel == Panel.LETTERS && lang == Lang.ZH

    private fun syncInlineComposing() {
        val ic = currentInputConnection
        if (ic == null) {
            if (!hasComposition()) inlineComposing.reset()
            return
        }
        val display = if (hasComposition()) pinyinDisplay() else ""
        val action = inlineComposing.sync(display, inlineComposingAllowed(), SystemClock.elapsedRealtime())
        when (action) {
            InlineComposingTracker.SyncAction.None -> Unit
            is InlineComposingTracker.SyncAction.Set -> {
                runCatching { ic.setComposingText(action.text, 1) }
            }
            InlineComposingTracker.SyncAction.Clear -> {
                runCatching {
                    ic.beginBatchEdit()
                    ic.setComposingText("", 1)
                    ic.finishComposingText()
                    ic.endBatchEdit()
                }
            }
        }
    }

    private fun clearComposition(clearInline: Boolean = true) {
        if (clearInline && inlineComposing.active) {
            val action = inlineComposing.sync("", allowed = false, nowMs = SystemClock.elapsedRealtime())
            if (action == InlineComposingTracker.SyncAction.Clear) {
                runCatching {
                    currentInputConnection?.let { ic ->
                        ic.beginBatchEdit()
                        ic.setComposingText("", 1)
                        ic.finishComposingText()
                        ic.endBatchEdit()
                    }
                }
            }
        }
        composing.clear()
        t9LockedSyllables.clear()
        t9LockedDigits.clear()
        t9Digits.clear()
        t9JustLocked = false
        t9ConstraintController.clear()
        collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
        expandedFocusSlot = null
        expandedSingleCharTab = false
        expandedSingleCharPinyin = null
        invalidateSlotOptionsCache()
        t9Sidebar = emptyList()
        t9SidebarConsumed = emptyList()
        t9SidebarKinds = emptyList()
        t9SidebarStale = false
        t9HasValidDecode = false
        t9DisplayState.clear()
        clearPartialComposition()
        candidates = emptyList()
        pendingRemoteCandidates = null
        customMatches = emptyList()
        extras = emptyList()
        localMeta = emptyMap()
        normalizedPinyin = ""
        val seq = decodeInputSeq.incrementAndGet()
        decodeDoneSeq.set(seq)
        generation = remoteRerankCoordinator.nextGeneration()
        remoteRerankCoordinator.cancelPendingAndInFlight()
    }

    private fun clearPartialComposition() {
        partialText.clear()
        partialPinyins.clear()
    }

    private fun scheduleUserDataFlush() {
        mainHandler.removeCallbacks(flushUserDataRunnable)
        mainHandler.postDelayed(flushUserDataRunnable, USER_DATA_FLUSH_DELAY_MS)
    }

    private fun flushUserDataAsync() {
        val s = session ?: return
        submitSafe(userDataExecutor) {
            runCatching {
                if (s.hasDirtyUserData()) {
                    val snap = s.exportUserDataSnapshot()
                    userDataStore.save(snap.bytes)
                    s.markUserDataSaved(snap.seq)
                }
            }.onFailure { Log.w(TAG, "user data flush failed", it) }
        }
    }

    private fun saveUserDataOnExecutorSync(bytes: ByteArray) {
        if (userDataExecutor.isShutdown) {
            userDataStore.save(bytes)
            return
        }
        userDataExecutor.submit<Unit> {
            userDataStore.save(bytes)
        }.get(USER_DATA_SYNC_FLUSH_TIMEOUT_MS, TimeUnit.MILLISECONDS)
    }

    private fun updateComposition() {
        if (!hasComposition()) {
            clearComposition()
            expanded = false
            render()
            return
        }
        syncInlineComposing()
        scheduleDecode()
        if (!expanded) {
            root?.showKeys(currentLayout())
        }
        renderTopBarPreeditOnly()
    }

    private fun allocateNextGeneration(): ULong {
        val nextGen = remoteRerankCoordinator.nextGeneration()
        generation = nextGen
        return nextGen
    }

    private fun scheduleDecode() {
        val seq = decodeInputSeq.incrementAndGet()
        val curEpoch = epoch
        val useT9 = isT9Active
        val isEmoji = emojiSearch
        val isPwd = isPassword
        val pinyinSyms = ImePrefs.pinyinSymbols(this)
        val tradOn = traditionalOutput
        val phraseSnapshot = if (isPwd || isEmoji) CustomPhraseSnapshot.EMPTY else customPhraseSnapshot
        val nextGen = allocateNextGeneration()
        remoteRerankCoordinator.cancelPendingAndInFlight()
        pendingRemoteCandidates = null
        val raw26 = composing.toString()
        val lockedCopy = t9LockedSyllables.toList()
        val digitsCopy = t9Digits.toString()
        val constraintsCopy = if (useT9) t9ConstraintController.activeConstraints.toList() else emptyList()
        val focusSlotCopy = if (useT9) currentFocusSlotPair() else null
        val left = textBeforeCursor()
        // Keep T9DisplayState intact for optimistic preedit display until fresh engine result lands.
        submitSafe(decodeExecutor) {
            if (decodeInputSeq.get() != seq) return@submitSafe
            val out = computeDecodeOutput(
                curEpoch,
                nextGen,
                useT9,
                isEmoji,
                isPwd,
                pinyinSyms,
                tradOn,
                phraseSnapshot,
                raw26,
                lockedCopy,
                digitsCopy,
                constraintsCopy,
                focusSlotCopy,
                left,
            )
            mainHandler.post { applyDecodeOutput(seq, out) }
        }
    }

    private fun ensureLatestDecodedSync(forCommit: Boolean = false) {
        if (!hasComposition()) return
        if (decodeDoneSeq.get() >= decodeInputSeq.get()) return
        val seq = decodeInputSeq.incrementAndGet()
        val curEpoch = epoch
        val useT9 = isT9Active
        val isEmoji = emojiSearch
        val nextGen = allocateNextGeneration()
        remoteRerankCoordinator.cancelPendingAndInFlight()
        val constraintsCopy = if (useT9) t9ConstraintController.activeConstraints.toList() else emptyList()
        val focusSlotCopy = if (useT9 && !forCommit) currentFocusSlotPair() else null
        val out = computeDecodeOutput(
            curEpoch,
            nextGen,
            useT9,
            isEmoji,
            isPassword,
            ImePrefs.pinyinSymbols(this),
            traditionalOutput,
            if (isPassword || isEmoji) CustomPhraseSnapshot.EMPTY else customPhraseSnapshot,
            composing.toString(),
            t9LockedSyllables.toList(),
            t9Digits.toString(),
            constraintsCopy,
            focusSlotCopy,
            textBeforeCursor(),
        )
        applyDecodeOutput(seq, out, forCommit = forCommit)
    }

    private fun computeDecodeOutput(
        curEpoch: ULong,
        nextGen: ULong,
        useT9: Boolean,
        isEmojiSearch: Boolean,
        isPwd: Boolean,
        pinyinSymbolsOn: Boolean,
        traditionalOn: Boolean,
        phraseSnapshot: CustomPhraseSnapshot,
        raw26: String,
        lockedCopy: List<String>,
        digitsCopy: String,
        t9Constraints: List<T9Constraint>,
        focusSlotCopy: Pair<Int, Int>?,
        left: String,
    ): DecodeOutput {
        val s = session
        val started = SystemClock.elapsedRealtimeNanos()
        if (useT9) {
            val ffiConstraints = t9Constraints.map {
                FfiT9SlotConstraint(it.startDigit.toUInt(), it.endDigit.toUInt(), it.syllable)
            }
            val result = s?.let { engine ->
                runCatching { engine.decodeT9Constrained(lockedCopy, digitsCopy, ffiConstraints, left, 32u) }
                    .onFailure { Log.w(TAG, "t9 decode failed", it) }
                    .getOrNull()
            }
            if (Log.isLoggable(TAG, Log.DEBUG)) {
                val ms = (SystemClock.elapsedRealtimeNanos() - started) / 1_000_000.0
                Log.d(
                    TAG,
                    "t9 decode %.1f ms, %d locked, %d digits, %d constraints, %d candidates".format(
                        ms,
                        lockedCopy.size,
                        digitsCopy.length,
                        ffiConstraints.size,
                        result?.candidates?.size ?: 0,
                    ),
                )
            }
            val normPy = result?.normalizedPinyin.orEmpty()
            val dispPy = result?.pinyinDisplay.orEmpty()
            val decoded = result?.candidates.orEmpty()
                .filter { it.text.isNotEmpty() }
                .map {
                    Cand(
                        text = it.text,
                        pinyin = it.pinyin,
                        consumed = it.consumedBytes.toInt(),
                        fromPc = false,
                        isTailCompletion = it.isTailCompletion,
                        baseScore = it.scoreMilli?.let { m -> m / 1000f },
                        isLowConfidence = it.isLowConfidence,
                        syllableSpans = it.syllableSpans.map { sp ->
                            T9Span(sp.startDigit.toInt(), sp.endDigit.toInt(), sp.syllable)
                        },
                    )
                }
            val fallbackText = lockedCopy.joinToString("") + digitsCopy.replace("'", "")
            val words = decoded.ifEmpty { listOf(Cand(fallbackText, "", 0, fromPc = false)) }
            val exactReadings = decoded
                .asSequence()
                .filter { !it.isTailCompletion && it.consumed == 0 && it.pinyin.isNotBlank() }
                .map { it.pinyin.replace(" ", "").replace("'", "") }
                .filter { it.isNotEmpty() }
                .distinct()
                .take(3)
                .toList()
                .ifEmpty {
                    val fallback = normPy.replace(" ", "").replace("'", "")
                    if (fallback.isNotEmpty()) listOf(fallback) else emptyList()
                }
            val matchedCustom = if (!isPwd && phraseSnapshot.list.isNotEmpty()) {
                val seenTexts = LinkedHashSet<String>()
                val matched = ArrayList<CustomPhrase>()
                for (phrase in CustomPhraseStore.matchT9(phraseSnapshot.list, lockedCopy, digitsCopy, phraseSnapshot.t9Index, t9Constraints)) {
                    if (seenTexts.add(phrase.text)) matched.add(phrase)
                }
                for (reading in exactReadings) {
                    for (phrase in CustomPhraseStore.matchExact(phraseSnapshot.list, reading)) {
                        if (seenTexts.add(phrase.text)) matched.add(phrase)
                    }
                }
                matched.sortedBy { it.rank }.take(5)
            } else {
                emptyList()
            }
            val nextExtras = if (exactReadings.isNotEmpty()) {
                symbolExtrasMulti(exactReadings, words, isPwd, pinyinSymbolsOn, traditionalOn)
            } else {
                emptyList()
            }
            val finalCands = mergeCustomAndExtras(words, matchedCustom, nextExtras)
            val meta = words.associate {
                it.text to LocalMeta(it.pinyin, it.consumed, it.isTailCompletion, it.baseScore, it.syllableSpans)
            }
            val sidebarItems = result?.sidebar.orEmpty()
            val sidebar = sidebarItems.map { it.syllable }
            val sidebarCons = sidebarItems.map { it.consumedDigits.toInt() }
            val sidebarKinds = sidebarItems.map { it.kind }
            val hasValidDecode = (result?.exactCandidateCount ?: 0u) > 0u ||
                normPy.any { it in 'a'..'z' } ||
                dispPy.any { it in 'a'..'z' }
            val exactSpanLists = words
                .asSequence()
                .filter { !it.isTailCompletion && it.consumed == 0 && it.syllableSpans.any { sp -> sp.isUnlockedSpan } }
                .map { it.syllableSpans }
                .toList()
                .ifEmpty {
                    words
                        .asSequence()
                        .filter { it.consumed == 0 && it.syllableSpans.any { sp -> sp.isUnlockedSpan } }
                        .map { it.syllableSpans }
                        .take(1)
                        .toList()
                }
            val freshPills = T9ConstraintController.buildPillSlots(lockedCopy.size, exactSpanLists, t9Constraints)
            val resolvedSlotForQuery = T9ConstraintController.reconcileFocusSlot(
                previous = focusSlotCopy,
                pills = freshPills,
                fallbackToDefault = true,
            )?.let { it.startDigit to it.endDigit }
            val slotOptions = if (s != null && resolvedSlotForQuery != null && resolvedSlotForQuery.second > resolvedSlotForQuery.first) {
                runCatching {
                    s.queryT9SlotOptions(
                        lockedCopy,
                        digitsCopy,
                        ffiConstraints,
                        resolvedSlotForQuery.first.toUInt(),
                        resolvedSlotForQuery.second.toUInt(),
                    )
                }.getOrDefault(emptyList()).map {
                    Layouts.T9CollapsedSlotOption(
                        startDigit = it.startDigit.toInt(),
                        endDigit = it.endDigit.toInt(),
                        syllable = it.syllable,
                        isCrossBoundary = it.isCrossBoundary,
                    )
                }
            } else {
                emptyList()
            }
            return DecodeOutput(
                epoch = curEpoch,
                generation = nextGen,
                left = left,
                isT9 = true,
                normalizedPinyin = normPy,
                t9PinyinDisplay = dispPy,
                t9LockedSnapshot = lockedCopy,
                t9DigitsSnapshot = digitsCopy,
                t9HasValidDecode = hasValidDecode,
                t9Sidebar = sidebar,
                t9SidebarConsumed = sidebarCons,
                t9SidebarKinds = sidebarKinds,
                t9SlotOptionsSlot = resolvedSlotForQuery,
                t9SlotOptions = slotOptions,
                customMatches = matchedCustom,
                extras = nextExtras,
                candidates = finalCands,
                localMeta = meta,
            )
        }

        val result = s?.let { engine ->
            runCatching { engine.decodeLocal(raw26, left, 32u) }
                .onFailure { Log.w(TAG, "decode failed", it) }
                .getOrNull()
        }
        if (Log.isLoggable(TAG, Log.DEBUG)) {
            val ms = (SystemClock.elapsedRealtimeNanos() - started) / 1_000_000.0
            Log.d(TAG, "decode %.1f ms, %d letters, %d candidates".format(ms, raw26.length, result?.candidates?.size ?: 0))
        }
        val normPy = result?.normalizedPinyin.orEmpty()
        val decoded = result?.candidates.orEmpty()
            .filter { it.text.isNotEmpty() }
            .map {
                Cand(
                    text = it.text,
                    pinyin = it.pinyin,
                    consumed = it.consumedBytes.toInt(),
                    fromPc = false,
                    isTailCompletion = it.isTailCompletion,
                    baseScore = it.scoreMilli?.let { m -> m / 1000f },
                )
            }
        val words = decoded.ifEmpty { listOf(Cand(raw26.replace("'", ""), "", 0, fromPc = false)) }
        if (isEmojiSearch) {
            val searched = emojiSearchResults(raw26, words, traditionalOn)
            return DecodeOutput(
                epoch = curEpoch,
                generation = nextGen,
                left = left,
                isT9 = false,
                normalizedPinyin = normPy,
                t9PinyinDisplay = "",
                t9LockedSnapshot = emptyList(),
                t9DigitsSnapshot = "",
                t9HasValidDecode = false,
                t9Sidebar = emptyList(),
                t9SidebarConsumed = emptyList(),
                t9SidebarKinds = emptyList(),
                customMatches = emptyList(),
                extras = emptyList(),
                candidates = searched,
                localMeta = emptyMap(),
            )
        }
        val matchedCustom = if (!isPwd) CustomPhraseStore.matchExact(phraseSnapshot.list, raw26) else emptyList()
        val nextExtras = symbolExtras(raw26, words, isPwd, pinyinSymbolsOn, traditionalOn)
        val finalCands = mergeCustomAndExtras(words, matchedCustom, nextExtras)
        val meta = words.associate { it.text to LocalMeta(it.pinyin, it.consumed, it.isTailCompletion, it.baseScore) }
        return DecodeOutput(
            epoch = curEpoch,
            generation = nextGen,
            left = left,
            isT9 = false,
            normalizedPinyin = normPy,
            t9PinyinDisplay = "",
            t9LockedSnapshot = emptyList(),
            t9DigitsSnapshot = "",
            t9HasValidDecode = false,
            t9Sidebar = emptyList(),
            t9SidebarConsumed = emptyList(),
            t9SidebarKinds = emptyList(),
            customMatches = matchedCustom,
            extras = nextExtras,
            candidates = finalCands,
            localMeta = meta,
        )
    }

    private fun applyDecodeOutput(seq: Long, out: DecodeOutput, forCommit: Boolean = false) {
        if (decodeDoneSeq.get() < seq) decodeDoneSeq.set(seq)
        if (seq != decodeInputSeq.get() || out.epoch != epoch || !hasComposition()) return
        pendingRemoteCandidates = null
        normalizedPinyin = out.normalizedPinyin
        if (out.isT9) {
            t9DisplayState.onDecodeResult(out.t9LockedSnapshot, out.t9DigitsSnapshot, out.t9PinyinDisplay)
            t9Sidebar = out.t9Sidebar
            t9SidebarConsumed = out.t9SidebarConsumed
            t9SidebarKinds = out.t9SidebarKinds
            t9SidebarStale = false
            t9HasValidDecode = out.t9HasValidDecode
            if (out.t9SlotOptionsSlot != null) {
                cachedSlotOptionsSlot = out.t9SlotOptionsSlot
                cachedSlotOptions = out.t9SlotOptions
                inFlightSlotOptionsSlot = null
            } else {
                invalidateSlotOptionsCache()
            }
        }
        customMatches = out.customMatches
        extras = out.extras
        candidates = out.candidates
        localMeta = out.localMeta
        if (out.isT9) {
            val freshPills = currentT9PillSlots()
            collapsedRailTarget = T9ConstraintController.reconcileCollapsedRailTarget(collapsedRailTarget, freshPills)
            if (expandedFocusSlot != null || expanded) {
                expandedFocusSlot = T9ConstraintController.reconcileFocusSlot(
                    previous = expandedFocusSlot,
                    pills = freshPills,
                    fallbackToDefault = expanded,
                )?.let { it.startDigit to it.endDigit }
            }
        }
        if (forCommit) return
        syncInlineComposing()
        render(resetCandidateScroll = true)
        if (!emojiSearch) requestRemoteRerank(out.left, out.epoch, out.generation)
    }

    /**
     * Emoji for the pinyin being searched: CLDR keywords equal to the top words, the hand-made table
     * (xiaolian), then keywords that begin with the words (笑 → 笑脸 笑哭) and table entries that begin
     * with the letters (xiao → xiaolian, xiaoku).
     */
    private fun emojiSearchResults(raw: String, words: List<Cand>, traditionalOn: Boolean): List<Cand> {
        val letters = raw.replace("'", "")
        val top = words.take(5).map { c ->
            if (traditionalOn) runCatching { convertScriptToSimplified(c.text) }.getOrDefault(c.text) else c.text
        }.filter { it.isNotEmpty() }
        val found = LinkedHashSet<String>()
        top.forEach { found += EmojiData.emojiForWord(this, it) }
        SymbolData.PINYIN_SYMBOLS[letters]?.filterTo(found) { EmojiData.itemOf(it) != null }
        top.forEach { found += EmojiData.emojiForPrefix(this, it) }
        for ((key, list) in SymbolData.PINYIN_SYMBOLS) {
            if (key.length > letters.length && key.startsWith(letters)) list.filterTo(found) { EmojiData.itemOf(it) != null }
        }
        return found.take(MAX_SEARCH_RESULTS).map { Cand(it, "", 0, fromPc = false, extra = true) }
    }

    private fun searchStatus() = TopBar.LinkStatus(
        if (hasComposition() && candidates.isEmpty()) "搜索表情 · 没找到" else "搜索表情",
        TopBar.Tone.OFF,
    )

    private fun endEmojiSearch() {
        if (!emojiSearch) return
        emojiSearch = false
        // The search pinyin is not text to keep.
        clearComposition()
        expanded = false
    }

    /**
     * Emoji and symbols for the pinyin: the hand-made table first (jiantou → → ⇒), then the emoji
     * CLDR files under the first whole-input words (笑脸 → 😀 😃). CLDR's symbols stay out: its
     * keywords for them are loose (中国 → ¥). At most five, all of them extras.
     */
    private fun symbolExtras(
        raw: String,
        words: List<Cand>,
        isPwd: Boolean,
        pinyinSymbolsOn: Boolean,
        traditionalOn: Boolean,
    ): List<Cand> = symbolExtrasMulti(
        readings = listOf(raw.replace("'", "")),
        words = words,
        isPwd = isPwd,
        pinyinSymbolsOn = pinyinSymbolsOn,
        traditionalOn = traditionalOn,
    )

    private fun symbolExtrasMulti(
        readings: List<String>,
        words: List<Cand>,
        isPwd: Boolean,
        pinyinSymbolsOn: Boolean,
        traditionalOn: Boolean,
    ): List<Cand> {
        if (isPwd || !pinyinSymbolsOn) return emptyList()
        val found = LinkedHashSet<String>()
        for (reading in readings) {
            val clean = reading.replace("'", "")
            if (clean.isNotEmpty()) {
                SymbolData.PINYIN_SYMBOLS[clean]?.let { found += it }
            }
        }
        for (w in words.asSequence().filter { !it.isTailCompletion && it.consumed == 0 }.take(2)) {
            val lookup = if (traditionalOn) {
                runCatching { convertScriptToSimplified(w.text) }.getOrDefault(w.text)
            } else {
                w.text
            }
            EmojiData.emojiForWord(this, lookup).take(3).forEach { found += it }
        }
        return found.filter { e -> words.none { it.text == e } }.take(5).map { Cand(it, "", 0, fromPc = false, extra = true) }
    }

    /** Extras go after the first two words; custom phrases slot cleanly into their configured ranks. */
    private fun mergeCustomAndExtras(
        words: List<Cand>,
        custom: List<CustomPhrase>,
        extra: List<Cand>,
    ): List<Cand> {
        val base = withExtras(words, extra)
        if (custom.isEmpty()) return base
        val out = ArrayList<Cand>(base.size + custom.size)
        out.addAll(base)
        for (phrase in custom) {
            if (out.any { it.text == phrase.text }) continue
            val slot = (phrase.rank - 1).coerceIn(0, out.size)
            out.add(slot, Cand(phrase.text, "", 0, fromPc = false, extra = true, custom = true))
        }
        return out
    }

    /** Extras go after the first two words, never ahead of what the user most likely means. */
    private fun withExtras(words: List<Cand>, extra: List<Cand>): List<Cand> {
        if (extra.isEmpty()) return words
        val at = minOf(EXTRAS_AT, words.size)
        return words.take(at) + extra + words.drop(at)
    }

    private fun textBeforeCursor(): String {
        val extra = if (inlineComposing.active) inlineComposing.text.length else 0
        val raw = runCatching {
            currentInputConnection?.getTextBeforeCursor(LEFT_CONTEXT_CHARS + extra, 0)?.toString()
        }.getOrNull().orEmpty()
        return inlineComposing.stripFromLeftContext(raw).takeLast(LEFT_CONTEXT_CHARS)
    }

    /** Commits [c] and keeps whatever pinyin or T9 digits it did not convert composing. */
    private fun applyPick(c: Cand, learn: Boolean = true, triggerPrediction: Boolean = false) {
        remoteRerankCoordinator.cancelPendingAndInFlight()
        pendingRemoteCandidates = null
        val usingT9 = t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()
        val leftBefore = if ((learn || triggerPrediction) && !c.extra && !isSensitiveInput) textBeforeCursor() else ""
        val assembledWord = if (partialText.isNotEmpty()) partialText.toString() + c.text else c.text
        val nowMs = SystemClock.elapsedRealtime()
        autoReplaceUndoBuffer.clear()
        if (usingT9) {
            val prevLocked = t9LockedSyllables.toList()
            val prevLockedDigits = t9LockedDigits.toList()
            val prevDigits = t9Digits.toString()
            val prevDisplay = pinyinDisplay()
            val prevConstraints = t9ConstraintController.activeConstraints.toList()
            val lCount = t9LockedSyllables.size
            // Bijection with Rust `decode_t9` (SA-01): preserve trailing `'` so totalUnits matches 1:1.
            val engineDigits = t9Digits.toString()
            val totalUnits = lCount + engineDigits.length
            val isPartialBefore = c.consumed in 1 until totalUnits
            val effectivePinyin = c.pinyin.ifEmpty { if (!isPartialBefore) normalizedPinyin else "" }
            val rawBefore = effectivePinyin.replace(" ", "'").ifEmpty { prevDisplay }
            // RC-T9-6: strictly require matching pinyin and non-tail-completion so cross-reading
            // candidates never pollute rejectedTopText learning records.
            val topSameSpan = if (learn && !c.extra && !c.isTailCompletion && !isPassword && !noPersonalizedLearning && effectivePinyin.isNotEmpty()) {
                candidates.firstOrNull {
                    !it.extra && !it.isTailCompletion && it.consumed == c.consumed && it.pinyin == effectivePinyin
                }?.text?.takeIf { it != c.text }
            } else {
                null
            }

            val willFinish = c.consumed <= 0 || c.consumed >= totalUnits
            val undoPinyinEnabled = ImePrefs.backspaceRestoresPinyin(this)
            val canRecordUndo = willFinish && (!c.extra || c.custom) && !isSensitiveInput && undoPinyinEnabled
            if ((triggerPrediction || canRecordUndo) && (!c.extra || c.custom) && !isPassword) {
                ownCommitPendingCount += 1
                lastCommitTextLen = c.text.length
                lastCommitAtElapsed = nowMs
            }
            commitText(c.text)
            if (canRecordUndo) {
                composedUndoBuffer.record(
                    ComposedUndoSnapshot(
                        committedText = c.text,
                        restoreT9LockedSyllables = prevLocked,
                        restoreT9LockedDigits = prevLockedDigits,
                        restoreT9Digits = prevDigits,
                        restoreT9PinyinDisplay = prevDisplay,
                        restoreT9Constraints = prevConstraints,
                        recordedAtMs = nowMs,
                    ),
                    enabled = undoPinyinEnabled,
                    isSensitiveInput = isSensitiveInput,
                )
            } else {
                composedUndoBuffer.clear()
            }
            if (c.consumed <= 0 || c.consumed >= totalUnits) {
                t9LockedSyllables.clear()
                t9LockedDigits.clear()
                t9Digits.clear()
                t9ConstraintController.clear()
            } else if (c.consumed <= lCount) {
                repeat(c.consumed) {
                    if (t9LockedSyllables.isNotEmpty()) t9LockedSyllables.removeAt(0)
                    if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(0)
                }
                t9ConstraintController.clearJustConstrained()
            } else {
                val digitDrop = (c.consumed - lCount).coerceAtMost(t9Digits.length)
                val consumedPureDigits = T9ConstraintController.countPureT9Digits(t9Digits.substring(0, digitDrop))
                t9LockedSyllables.clear()
                t9LockedDigits.clear()
                t9Digits.delete(0, digitDrop)
                while (t9Digits.isNotEmpty() && t9Digits[0] == '\'') t9Digits.deleteCharAt(0)
                t9ConstraintController.onLeadingDigitsConsumed(consumedPureDigits)
                // Shift active rail/expanded focus coordinates left by -d_drop or reset if consumed.
                collapsedRailTarget = when (val cur = collapsedRailTarget) {
                    CollapsedRailTarget.Slot0Prefix -> CollapsedRailTarget.Slot0Prefix
                    is CollapsedRailTarget.SlotInterval -> {
                        if (cur.startDigit >= consumedPureDigits) {
                            CollapsedRailTarget.SlotInterval(
                                startDigit = cur.startDigit - consumedPureDigits,
                                endDigit = cur.endDigit - consumedPureDigits,
                                slotOrdinal = cur.slotOrdinal,
                            )
                        } else {
                            CollapsedRailTarget.Slot0Prefix
                        }
                    }
                }
                expandedFocusSlot = expandedFocusSlot?.let { (s, e) ->
                    if (s >= consumedPureDigits) (s - consumedPureDigits) to (e - consumedPureDigits) else null
                }
                invalidateSlotOptionsCache()
            }
            t9JustLocked = false

            val still = hasComposition()
            if (learn && !c.extra && !isPassword && !noPersonalizedLearning) {
                recordPickLearning(rawBefore, leftBefore, c, effectivePinyin, topSameSpan, still)
            } else if (!still) {
                clearPartialComposition()
            }

            if (!still) {
                clearComposition()
                if (triggerPrediction && !c.extra && !isPassword) {
                    onChineseWordCommitted(assembledWord, leftBefore + c.text)
                }
            } else {
                // Keep previous sidebar visible while stale so it never flashes back to punctuation.
                t9SidebarStale = true
                t9DisplayState.onSyllableLocked(t9LockedSyllables, t9Digits.toString())
                root?.keyboard?.scrollSideToTop()
                ensureLatestDecodedForContinuation()
            }
            return
        }

        val rawBefore = composing.toString()
        val isPartialBefore = c.consumed > 0 && c.consumed < rawBefore.length
        val topSameSpan = if (learn && !c.extra && !isPassword && !noPersonalizedLearning) {
            candidates.firstOrNull { !it.extra && it.consumed == c.consumed }?.text?.takeIf { it != c.text }
        } else {
            null
        }
        val effectivePinyin = c.pinyin.ifEmpty { if (!isPartialBefore) normalizedPinyin else "" }

        val willFinish26 = c.consumed <= 0 || c.consumed >= composing.length
        val undoPinyinEnabled26 = ImePrefs.backspaceRestoresPinyin(this)
        val canRecordUndo26 = willFinish26 && (!c.extra || c.custom) && !isSensitiveInput && undoPinyinEnabled26
        if ((triggerPrediction || canRecordUndo26) && (!c.extra || c.custom) && !isPassword) {
            ownCommitPendingCount += 1
            lastCommitTextLen = c.text.length
            lastCommitAtElapsed = nowMs
        }
        commitText(c.text)
        if (canRecordUndo26) {
            composedUndoBuffer.record(
                ComposedUndoSnapshot(
                    committedText = c.text,
                    restoreComposing26 = rawBefore,
                    recordedAtMs = nowMs,
                ),
                enabled = undoPinyinEnabled26,
                isSensitiveInput = isSensitiveInput,
            )
        } else {
            composedUndoBuffer.clear()
        }
        val n = if (c.consumed <= 0 || c.consumed >= composing.length) composing.length else c.consumed
        composing.delete(0, n)
        while (composing.isNotEmpty() && composing[0] == '\'') composing.deleteCharAt(0)

        if (learn && !c.extra && !isPassword && !noPersonalizedLearning) {
            recordPickLearning(rawBefore, leftBefore, c, effectivePinyin, topSameSpan, composing.isNotEmpty())
        } else if (composing.isEmpty()) {
            clearPartialComposition()
        }

        if (composing.isEmpty()) {
            clearComposition()
            if (triggerPrediction && !c.extra && !isPassword) {
                onChineseWordCommitted(assembledWord, leftBefore + c.text)
            }
        } else {
            ensureLatestDecodedForContinuation()
        }
    }

    private fun ensureLatestDecodedForContinuation() {
        syncInlineComposing()
        scheduleDecode()
    }

    private fun recordPickLearning(
        rawBefore: String,
        leftBefore: String,
        c: Cand,
        effectivePinyin: String,
        rejectedTopText: String?,
        stillComposing: Boolean,
    ) {
        val s = session ?: return
        val cls = fieldClass
        if (stillComposing) {
            if (effectivePinyin.isNotEmpty()) {
                partialText.append(c.text)
                partialPinyins.add(effectivePinyin)
            } else {
                clearPartialComposition()
            }
            if (c.text.length >= 2 && effectivePinyin.isNotEmpty()) {
                submitSafe(userDataExecutor) {
                    val dirty = runCatching {
                        s.recordSelection(cls, rawBefore, c.text, effectivePinyin, leftBefore, rejectedTopText)
                    }.getOrDefault(false)
                    if (dirty) mainHandler.post { scheduleUserDataFlush() }
                }
            }
            return
        }

        if (partialText.isNotEmpty() && partialPinyins.isNotEmpty() && effectivePinyin.isNotEmpty()) {
            val fullText = partialText.toString() + c.text
            val fullPinyin = (partialPinyins + effectivePinyin).joinToString(" ")
            clearPartialComposition()
            submitSafe(userDataExecutor) {
                val dirty = runCatching {
                    s.recordComposedTerm(cls, fullText, fullPinyin)
                }.getOrDefault(false)
                if (dirty) mainHandler.post { scheduleUserDataFlush() }
            }
        } else {
            clearPartialComposition()
            if (effectivePinyin.isNotEmpty()) {
                submitSafe(userDataExecutor) {
                    val dirty = runCatching {
                        s.recordSelection(cls, rawBefore, c.text, effectivePinyin, leftBefore, rejectedTopText)
                    }.getOrDefault(false)
                    if (dirty) mainHandler.post { scheduleUserDataFlush() }
                }
            }
        }
    }

    private fun pickCandidate(index: Int) {
        val visibleCandidate = if (index > 0) candidates.getOrNull(index) else null
        if (!emojiSearch) ensureLatestDecodedSync()
        val c = if (visibleCandidate != null) {
            candidates.firstOrNull { it.text == visibleCandidate.text && it.consumed == visibleCandidate.consumed }
                ?: candidates.getOrNull(index)
        } else {
            candidates.getOrNull(index)
        } ?: return
        if (emojiSearch) {
            // A found emoji: typed and remembered; the search stays open for the next one.
            commitText(c.text)
            if (!isPassword && !noPersonalizedLearning) ImePrefs.pushRecent(this, SymbolFamily.EMOJI, c.text)
            clearComposition()
            expanded = false
            render()
            return
        }
        applyPick(c, learn = true, triggerPrediction = true)
        expanded = false
        if (hasComposition()) {
            root?.showKeys(currentLayout())
            renderTopBarPreeditOnly()
        } else {
            render()
        }
    }

    private fun clearPrediction(clearChain: Boolean = false) {
        predictionCandidates = emptyList()
        predictionGeneration += 1uL
        if (clearChain) {
            lastCommittedPrev2 = ""
            lastCommittedPrev1 = ""
        }
    }

    private fun isHanCodePoint(cp: Int): Boolean =
        cp in 0x4E00..0x9FFF || cp in 0x3400..0x4DBF || cp in 0xF900..0xFAFF || cp in 0x20000..0x2FA1F

    private fun trailingHanWord(text: String, maxChars: Int = 8): String {
        if (text.isEmpty()) return ""
        var end = text.length
        var count = 0
        var start = end
        while (start > 0 && count < maxChars) {
            val cp = Character.codePointBefore(text, start)
            if (!isHanCodePoint(cp)) break
            start -= Character.charCount(cp)
            count += 1
        }
        return if (start < end) text.substring(start, end) else ""
    }

    private fun onChineseWordCommitted(committedWord: String, leftAfterCommit: String) {
        if (isSensitiveInput || lang != Lang.ZH || panel != Panel.LETTERS || emojiSearch || !ImePrefs.nextWord(this)) {
            clearPrediction(clearChain = true)
            return
        }
        val word = trailingHanWord(committedWord)
        if (word.isEmpty()) {
            clearPrediction(clearChain = true)
            return
        }
        val s = session ?: return
        val cls = fieldClass
        val prev1Before = lastCommittedPrev1
        if (prev1Before.isNotEmpty()) {
            if (!noPersonalizedLearning) {
                submitSafe(userDataExecutor) {
                    val dirty = runCatching { s.recordNextWordPair(cls, prev1Before, word) }.getOrDefault(false)
                    if (dirty) mainHandler.post { scheduleUserDataFlush() }
                }
            }
            lastCommittedPrev2 = prev1Before
            lastCommittedPrev1 = word
        } else {
            lastCommittedPrev2 = ""
            lastCommittedPrev1 = word
        }
        val curEpoch = epoch
        val predGen = allocateNextGeneration()
        predictionGeneration = predGen
        val prev2Copy = lastCommittedPrev2
        val prev1Copy = lastCommittedPrev1
        val leftCopy = leftAfterCommit.takeLast(LEFT_CONTEXT_CHARS)
        submitSafe(decodeExecutor) {
            if (curEpoch != epoch || isSensitiveInput) return@submitSafe
            val local = runCatching {
                s.predictNextWordsLocal(cls, leftCopy, prev2Copy, prev1Copy, 8u)
            }.getOrDefault(emptyList())
            mainHandler.post {
                if (curEpoch != epoch || predGen != predictionGeneration || hasComposition() ||
                    isSensitiveInput || lang != Lang.ZH || panel != Panel.LETTERS || !ImePrefs.nextWord(this)
                ) {
                    return@post
                }
                predictionCandidates = local.map { TopBar.Candidate(it.text, fromPc = it.fromPc) }
                renderTopBar()
                if (predictionCandidates.size >= 2 && remoteRerankCoordinator.canDispatchRemote()) {
                    val localTexts = predictionCandidates.map { it.text }
                    val netGen = networkGen
                    val peerGen = peerSessionGen
                    submitSafe(rerankExecutor) {
                        if (curEpoch != epoch || remoteRerankCoordinator.currentGeneration() != predGen ||
                            isSensitiveInput || runMode == RunMode.LOCAL_ONLY
                        ) {
                            return@submitSafe
                        }
                        val fused = runCatching {
                            s.requestRemoteNextWordRerank(cls, curEpoch, predGen, leftCopy, prev1Copy, localTexts, REMOTE_TIMEOUT_MS)
                        }.getOrNull()
                        drainHubUnauthorizedIfNeeded(s)
                        val latestPeer = runCatching { s.activePeerInfo() }.getOrNull()
                        if (fused != null && fused.usedRemote) {
                            mainHandler.post {
                                if (netGen == networkGen && peerGen == peerSessionGen &&
                                    !isSensitiveInput && latestPeer != null
                                ) {
                                    syncActivePeerChannelIfPromoted(s, latestPeer, netGen)
                                }
                                if (curEpoch != epoch || predGen != predictionGeneration || hasComposition() ||
                                    isSensitiveInput || lang != Lang.ZH || panel != Panel.LETTERS
                                ) {
                                    return@post
                                }
                                predictionCandidates = fused.candidates.map { TopBar.Candidate(it.text, fromPc = it.fromRemote) }
                                renderTopBar()
                            }
                        } else {
                            mainHandler.post {
                                if (netGen != networkGen || peerGen != peerSessionGen || isSensitiveInput) return@post
                                if (latestPeer != null) {
                                    syncActivePeerChannelIfPromoted(s, latestPeer, netGen)
                                } else if (activePeer != null) {
                                    updateActivePeer(null)
                                    remoteRerankCoordinator.markPeerOffline()
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /** Converts all pending pinyin/T9 with the first candidates, as when punctuation ends a phrase. */
    private fun commitAllComposition() {
        if (emojiSearch) {
            // Search pinyin converts to nothing: punctuation typed mid-search just drops it.
            clearComposition()
            expanded = false
            return
        }
        var guard = 0
        while (hasComposition() && guard++ < 16) {
            ensureLatestDecodedSync(forCommit = true)
            if (candidates.isEmpty()) {
                val seq = decodeInputSeq.incrementAndGet()
                val curEpoch = epoch
                val useT9 = isT9Active
                val nextGen = allocateNextGeneration()
                val out = computeDecodeOutput(
                    curEpoch,
                    nextGen,
                    useT9,
                    false,
                    isPassword,
                    ImePrefs.pinyinSymbols(this),
                    traditionalOutput,
                    if (isPassword) CustomPhraseSnapshot.EMPTY else customPhraseSnapshot,
                    composing.toString(),
                    t9LockedSyllables.toList(),
                    t9Digits.toString(),
                    if (useT9) t9ConstraintController.activeConstraints.toList() else emptyList(),
                    null,
                    textBeforeCursor(),
                )
                applyDecodeOutput(seq, out, forCommit = true)
            }
            val first = candidates.firstOrNull() ?: break
            applyPick(first)
        }
        if (hasComposition()) {
            val tail = if (composing.isNotEmpty()) {
                composing.toString().replace("'", "")
            } else {
                rawT9Fallback().replace("'", "")
            }
            commitText(tail)
        }
        clearComposition()
        expanded = false
    }

    private fun commitText(text: String) {
        inlineComposing.onCommitText(SystemClock.elapsedRealtime())
        currentInputConnection?.commitText(text, 1)
    }

    // ------------------------------------------------------------------ P2P collaboration

    @Volatile private var activePeer: uniffi.ime_ffi.ActivePeerInfoFfi? = null
    private var peerSessionGen: Long = 0L

    private fun peerReady(): Boolean {
        val s = session ?: return false
        return !isSensitiveInput && runMode != RunMode.LOCAL_ONLY && runCatching { s.hasConfiguredPeer() }.getOrDefault(false)
    }

    private fun medianLatency(): Long = latencies.sorted()[latencies.size / 2]

    private fun shortPeerName(name: String): String = PeerChannelLabels.shortPeerName(name)

    private fun linkLabelPrefix(): String =
        PeerChannelLabels.topBarPrefix(runMode, activePeer?.deviceName, activePeer?.channel)

    private fun updateActivePeer(info: uniffi.ime_ffi.ActivePeerInfoFfi?) {
        val hadPeer = activePeer != null
        if (PeerChannelLabels.shouldClearLatenciesOnChannelChange(activePeer?.channel, info?.channel)) {
            latencies.clear()
        }
        activePeer = info
        ImePrefs.activePeerSnapshot = info
        if (info != null) {
            ImePrefs.lastPeerFailReason = ""
        }
        syncWifiLowLatencyLock()
        if (info != null) {
            peerSessionGen += 1L
            remoteRerankCoordinator.onPeerConnected()
        } else if (hadPeer) {
            remoteRerankCoordinator.onPeerDisconnected()
        }
    }

    /**
     * Synchronizes UI badge, latency window, Wi-Fi lock, and `imehub` link-state beacon when
     * `ActiveActiveDuplicate` 0 ms failover promotes a secondary leg (e.g. `LAN`/`STUN` ->
     * `UDP_RELAY`) inside Rust while the session remains live.
     */
    private fun syncActivePeerChannelIfPromoted(
        s: MobileImeSession,
        latestPeer: uniffi.ime_ffi.ActivePeerInfoFfi,
        observedNetGen: Long,
    ) {
        if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY || observedNetGen != networkGen) return
        val prev = activePeer ?: return
        if (!PeerChannelLabels.hasActivePeerChannelOrIdentityChanged(
                previousDeviceIdHex = prev.deviceIdHex,
                previousChannel = prev.channel,
                nextDeviceIdHex = latestPeer.deviceIdHex,
                nextChannel = latestPeer.channel,
            )
        ) {
            return
        }
        if (PeerChannelLabels.shouldClearLatenciesOnChannelChange(prev.channel, latestPeer.channel)) {
            latencies.clear()
        }
        activePeer = latestPeer
        ImePrefs.activePeerSnapshot = latestPeer
        ImePrefs.lastPeerFailReason = ""
        syncWifiLowLatencyLock()
        refreshLink()
        renderTopBar(resetCandidateScroll = false)
        dispatchLinkStateBeacon(
            s = s,
            state = "connected",
            channel = latestPeer.channel,
            targetId = latestPeer.deviceIdHex,
            failReason = "",
            expectedEpoch = epoch,
            expectedGen = observedNetGen,
            expectedSeq = null,
        )
    }

    private fun refreshLink() {
        val prefix = linkLabelPrefix()
        val peer = activePeer
        link = when {
            !peerReady() -> TopBar.LinkStatus("本机", TopBar.Tone.OFF)
            peer != null && remoteRerankCoordinator.degradeState == RemoteRerankCoordinator.LinkDegradeState.BACKOFF -> {
                val backoffRemS = ((remoteRerankCoordinator.backoffRemainingMs(SystemClock.elapsedRealtime()) + 999L) / 1000L).toInt()
                val text = if (backoffRemS > 0) "响应慢 ${backoffRemS}s · 点按" else "响应慢 · 点按"
                TopBar.LinkStatus(
                    text = text,
                    tone = TopBar.Tone.WARN,
                    compactText = "响应慢",
                    clickable = true,
                    contentDescription = "电脑响应超时退避中，点按立即重试，长按进入协同设置",
                )
            }
            peer != null -> {
                val rtt = if (latencies.isNotEmpty()) medianLatency() else peer.rttMs.toLong()
                val tone = if (latencies.isNotEmpty() && rtt > SLOW_LINK_WARN_MS) TopBar.Tone.WARN else TopBar.Tone.OK
                TopBar.LinkStatus(
                    text = "$prefix · ${rtt}ms",
                    tone = tone,
                    compactText = "PC·${rtt}ms",
                    clickable = true,
                    contentDescription = "已连接电脑，点按查看通道，长按进入协同设置",
                )
            }
            peerLinkStateCoordinator.phase == PeerLinkStateCoordinator.Phase.CONNECTING ->
                TopBar.LinkStatus(
                    text = "尝试连接…",
                    tone = TopBar.Tone.WARN,
                    compactText = "连接中…",
                    clickable = false,
                    contentDescription = "正在尝试连接电脑，长按进入协同设置",
                )
            else -> {
                val specialChip = NetProtocolV2Ui.topBarOfflineChipForFailReason(ImePrefs.lastPeerFailReason)
                if (specialChip != null) {
                    TopBar.LinkStatus(
                        text = specialChip.text,
                        tone = TopBar.Tone.WARN,
                        compactText = specialChip.compactText,
                        clickable = true,
                        contentDescription = specialChip.contentDescription,
                    )
                } else {
                    val remS = peerLinkStateCoordinator.remainingRetrySeconds()
                    val text = if (remS > 0) "待重连 ${remS}s · 点按" else "待重连 · 点按"
                    TopBar.LinkStatus(
                        text = text,
                        tone = TopBar.Tone.OFF,
                        compactText = "待重连",
                        clickable = true,
                        contentDescription = "等待下一次自动检测，点按立即发起连接，长按进入协同设置",
                    )
                }
            }
        }
    }

    private fun describeFailReasonShort(slug: String): String =
        NetProtocolV2Ui.describeFailReasonShort(slug)

    private fun dispatchLinkStateBeacon(
        s: MobileImeSession,
        state: String,
        channel: String,
        targetId: String,
        failReason: String,
        expectedEpoch: ULong,
        expectedGen: Long,
        expectedSeq: Long?,
    ) {
        if (beaconExecutor.isShutdown || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return
        val key = "$state|$channel|$targetId|$failReason"
        val now = SystemClock.elapsedRealtime()
        if (state != "sleeping" && key == lastBeaconKey && now - lastBeaconAtElapsed < BEACON_THROTTLE_MS) {
            return
        }
        submitSafe(beaconExecutor) {
            if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
            if (state != "sleeping" && (expectedEpoch != epoch || expectedGen != networkGen)) return@submitSafe
            if (expectedSeq != null && expectedSeq != peerLinkStateCoordinator.currentAttemptSeq) return@submitSafe
            val cls = fieldClass
            if (cls == InputFieldClass.PASSWORD) return@submitSafe
            val sent = runCatching { s.reportLinkStateBeacon(cls, state, failReason) }.getOrDefault(false)
            if (sent) {
                lastBeaconKey = key
                lastBeaconAtElapsed = SystemClock.elapsedRealtime()
            }
            drainHubUnauthorizedIfNeeded(s)
        }
    }

    override fun onLinkStatusClick() {
        if (isSensitiveInput || isPassword) return
        when (peerLinkStateCoordinator.onUserTapStatusChip()) {
            PeerLinkStateCoordinator.TapOutcome.TRIGGERED_RECONNECT -> {
                resetMdnsCooldown()
            }
            PeerLinkStateCoordinator.TapOutcome.TRIGGERED_BACKOFF_REELECT -> {
                resetMdnsCooldown()
            }
            PeerLinkStateCoordinator.TapOutcome.SHOW_CONNECTED_INFO -> {
                val peer = activePeer ?: return
                val ch = PeerChannelLabels.settingsChannelBadge(peer.channel)
                root?.topBar?.flashStatus("已连接 · ${shortPeerName(peer.deviceName)} · $ch")
            }
            PeerLinkStateCoordinator.TapOutcome.ALREADY_CONNECTING,
            PeerLinkStateCoordinator.TapOutcome.LOCAL_ONLY -> Unit
        }
    }

    override fun onLinkStatusLongClick() {
        if (isSensitiveInput || isPassword) return
        runCatching {
            val intent = Intent(this, SettingsActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(SettingsActivity.EXTRA_ACTIVE_TAB, SettingsActivity.TAB_COLLAB)
            startActivity(intent)
        }
        requestHideSelf(0)
    }

    private fun drainHubUnauthorizedIfNeeded(
        s: MobileImeSession,
        appContext: Context = applicationContext,
    ): Boolean {
        val unlinked = persistHubUnauthorizedIfNeeded(appContext, credentialsStore, s)
        if (unlinked) {
            val refreshed = ImePrefs.activePeerSnapshot
            mainHandler.post {
                updateActivePeer(refreshed)
                peerLinkStateCoordinator.syncState(allowExitConnecting = true)
                refreshLink()
                renderTopBar()
            }
        } else {
            persistHubCredentialsUpdateIfNeeded(credentialsStore, s)
        }
        return unlinked
    }

    private fun triggerLazyPeerWakeup() {
        peerLinkStateCoordinator.requestWakeup(force = false)
    }

    private fun dispatchPeerWakeupOnExecutor(seq: Long, force: Boolean) {
        val s = session
        if (s == null || !peerReady() || p2pExecutor.isShutdown) {
            mainHandler.post { peerLinkStateCoordinator.onWakeupAborted(seq) }
            return
        }
        val e = epoch
        val gen = networkGen
        val capturedFieldClass = fieldClass
        if (!force && !sensitiveP2pLifecycle.shouldAllowPrewarm(capturedFieldClass, runMode == RunMode.LOCAL_ONLY)) {
            mainHandler.post { peerLinkStateCoordinator.onWakeupAborted(seq) }
            return
        }
        submitSafe(p2pExecutor) {
            if (e != epoch || gen != networkGen || isSensitiveInput || sensitiveP2pLifecycle.isScreenOff ||
                runMode == RunMode.LOCAL_ONLY || seq != peerLinkStateCoordinator.currentAttemptSeq
            ) {
                mainHandler.post { peerLinkStateCoordinator.onWakeupAborted(seq) }
                return@submitSafe
            }
            refreshLocalNetworkInterfacesOnExecutor(s)
            val preCooldownMs = if (force) 0L else runCatching { s.p2pReconnectCooldownMs().toLong() }.getOrDefault(0L)
            val connected = runCatching {
                if (force) s.wakeupPeerForce() else s.prewarmP2pForInput(capturedFieldClass)
            }.getOrDefault(false)
            drainHubUnauthorizedIfNeeded(s)
            if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY ||
                seq != peerLinkStateCoordinator.currentAttemptSeq
            ) {
                mainHandler.post { peerLinkStateCoordinator.onWakeupAborted(seq) }
                return@submitSafe
            }
            val info = if (connected) runCatching { s.activePeerInfo() }.getOrNull() else null
            val rustCooldownMs = if (connected) {
                0L
            } else {
                runCatching { s.p2pReconnectCooldownMs().toLong() }.getOrDefault(0L)
            }
            val failReason = if (connected && info != null) {
                ""
            } else {
                runCatching { s.lastDirectFailReason(fieldClass) }.getOrDefault("")
            }
            if (connected && info != null && e == epoch && gen == networkGen && !isSensitiveInput && ImePrefs.clipboardSync(this)) {
                pullLatestClipboardAsync(s)
            }
            if (!connected && seq == peerLinkStateCoordinator.currentAttemptSeq &&
                e == epoch && gen == networkGen && !isSensitiveInput && runMode != RunMode.LOCAL_ONLY
            ) {
                val now = SystemClock.elapsedRealtime()
                val eligibleForMdns = synchronized(mdnsLock) {
                    ClipboardSecurityPolicy.isMdnsEpochAllowed(
                        taskEpoch = e,
                        currentEpoch = epoch,
                        cancelledEpoch = mdnsCancelledEpoch,
                        isSensitive = isSensitiveInput,
                        isLocalOnly = runMode == RunMode.LOCAL_ONLY,
                    ) && (force || now - lastMdnsAttemptElapsed >= MDNS_COOLDOWN_MS)
                }
                if (eligibleForMdns) {
                    val creds = runCatching { credentialsStore.load() }.getOrNull()
                    if (creds != null) {
                        try {
                            val shouldStart = synchronized(mdnsLock) {
                                if (
                                    !ClipboardSecurityPolicy.isMdnsEpochAllowed(
                                        taskEpoch = e,
                                        currentEpoch = epoch,
                                        cancelledEpoch = mdnsCancelledEpoch,
                                        isSensitive = isSensitiveInput,
                                        isLocalOnly = runMode == RunMode.LOCAL_ONLY,
                                    )
                                ) {
                                    false
                                } else {
                                    lastMdnsAttemptElapsed = SystemClock.elapsedRealtime()
                                    true
                                }
                            }
                            if (shouldStart) {
                                val newHandle = MdnsPeerDiscovery.discoverPeerAddr(this, creds) { foundAddr ->
                                    val callbackAllowed = synchronized(mdnsLock) {
                                        if (activeMdnsEpoch == e) {
                                            activeMdnsHandle = null
                                            activeMdnsEpoch = 0uL
                                        }
                                        foundAddr != null && ClipboardSecurityPolicy.isMdnsEpochAllowed(
                                            taskEpoch = e,
                                            currentEpoch = epoch,
                                            cancelledEpoch = mdnsCancelledEpoch,
                                            isSensitive = isSensitiveInput,
                                            isLocalOnly = runMode == RunMode.LOCAL_ONLY,
                                        )
                                    }
                                    if (callbackAllowed && foundAddr != null) {
                                        submitSafe(p2pExecutor) {
                                            if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
                                            // Never disrupt an already-connected live session (e.g. a newer force reconnect via Relay/IPv6).
                                            if (runCatching { s.activePeerInfo() != null }.getOrDefault(false)) return@submitSafe
                                            val updatedOk = runCatching {
                                                s.updatePeerAddr(foundAddr)
                                                s.wakeupPeer()
                                            }.getOrDefault(false)
                                            drainHubUnauthorizedIfNeeded(s)
                                            val updatedInfo = if (updatedOk) runCatching { s.activePeerInfo() }.getOrNull() else null
                                            if (updatedOk && updatedInfo != null && e == epoch && gen == networkGen && !isSensitiveInput && ImePrefs.clipboardSync(this)) {
                                                pullLatestClipboardAsync(s)
                                            }
                                            mainHandler.post {
                                                if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@post
                                                if (updatedOk && updatedInfo != null) {
                                                    updateActivePeer(updatedInfo)
                                                    peerLinkStateCoordinator.onExternalConnected()
                                                }
                                            }
                                            if (updatedOk && updatedInfo != null) {
                                                dispatchLinkStateBeacon(
                                                    s = s,
                                                    state = "connected",
                                                    channel = updatedInfo.channel,
                                                    targetId = updatedInfo.deviceIdHex,
                                                    failReason = "",
                                                    expectedEpoch = e,
                                                    expectedGen = gen,
                                                    expectedSeq = null,
                                                )
                                            }
                                        }
                                    }
                                }
                                var previousHandle: MdnsPeerDiscovery.DiscoveryHandle? = null
                                var cancelNewImmediately = false
                                synchronized(mdnsLock) {
                                    if (
                                        !ClipboardSecurityPolicy.isMdnsEpochAllowed(
                                            taskEpoch = e,
                                            currentEpoch = epoch,
                                            cancelledEpoch = mdnsCancelledEpoch,
                                            isSensitive = isSensitiveInput,
                                            isLocalOnly = runMode == RunMode.LOCAL_ONLY,
                                        )
                                    ) {
                                        cancelNewImmediately = true
                                    } else {
                                        previousHandle = activeMdnsHandle
                                        activeMdnsHandle = newHandle
                                        activeMdnsEpoch = e
                                    }
                                }
                                previousHandle?.cancel()
                                if (cancelNewImmediately) {
                                    newHandle.cancel()
                                }
                            }
                        } finally {
                            creds.fill(0)
                        }
                    }
                }
            }
            mainHandler.post {
                if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) {
                    peerLinkStateCoordinator.onWakeupAborted(seq)
                    return@post
                }
                updateActivePeer(info)
                val connectedOk = connected && info != null
                ImePrefs.lastPeerFailReason = if (connectedOk) "" else failReason
                peerLinkStateCoordinator.onWakeupFinished(
                    seq = seq,
                    connected = connectedOk,
                    rustCooldownMs = rustCooldownMs,
                    suppressAutoRetry = !connectedOk && NetProtocolV2Ui.shouldSuppressAutoRetry(failReason),
                )
                if ((force || NetProtocolV2Ui.shouldSuppressAutoRetry(failReason)) && !connectedOk && failReason.isNotEmpty()) {
                    val hint = describeFailReasonShort(failReason)
                    if (hint.isNotEmpty()) root?.topBar?.flashStatus(hint)
                }
            }
            // Report diagnostic beacon off p2pExecutor; skip reporting if attempt merely hit local cooldown.
            val hitLocalCooldownOnly = !connected && preCooldownMs > 0L
            if (!hitLocalCooldownOnly && seq == peerLinkStateCoordinator.currentAttemptSeq) {
                if (connected && info != null) {
                    dispatchLinkStateBeacon(
                        s = s,
                        state = "connected",
                        channel = info.channel,
                        targetId = info.deviceIdHex,
                        failReason = "",
                        expectedEpoch = e,
                        expectedGen = gen,
                        expectedSeq = seq,
                    )
                } else {
                    dispatchLinkStateBeacon(
                        s = s,
                        state = "offline",
                        channel = "",
                        targetId = "",
                        failReason = failReason,
                        expectedEpoch = e,
                        expectedGen = gen,
                        expectedSeq = seq,
                    )
                }
            }
        }
    }

    private fun requestRemoteRerank(left: String, curEpoch: ULong, curGen: ULong) {
        if (session == null) return
        val inputs = candidates
            .asSequence()
            .filter { !it.extra }
            .map {
                RemoteRerankCoordinator.CandidateInput(
                    text = it.text,
                    pinyin = it.pinyin,
                    consumed = it.consumed,
                    isTailCompletion = it.isTailCompletion,
                    baseScore = it.baseScore,
                )
            }
            .toList()
        remoteRerankCoordinator.schedule(
            epoch = curEpoch,
            generation = curGen,
            normalizedPinyin = normalizedPinyin,
            leftContext = left,
            words = inputs,
        )
    }

    private fun onRemoteRerankSuccess(
        request: RemoteRerankCoordinator.RerankRequest,
        response: RemoteRerankCoordinator.RerankResponse,
    ) {
        if (request.epoch != epoch || request.generation != generation || !hasComposition() || isSensitiveInput) return
        latencies.addLast(response.elapsedMs)
        while (latencies.size > LATENCY_SAMPLES) latencies.removeFirst()
        val prefix = linkLabelPrefix()
        val medMs = medianLatency()
        link = TopBar.LinkStatus(
            text = "$prefix · ${medMs}ms",
            tone = if (medMs > SLOW_LINK_WARN_MS) TopBar.Tone.WARN else TopBar.Tone.OK,
            compactText = "PC·${medMs}ms",
            clickable = true,
            contentDescription = "已连接电脑，点按查看当前通道",
        )
        val currentWords = candidates.filter { !it.extra }
        val reranked = response.candidates.map { item ->
            val meta = localMeta[item.text]
            Cand(
                text = item.text,
                pinyin = meta?.pinyin.orEmpty(),
                consumed = meta?.consumed ?: request.targetConsumed,
                fromPc = item.fromRemote,
                isTailCompletion = meta?.isTailCompletion ?: false,
                baseScore = meta?.baseScore,
                isLowConfidence = item.isLowConfidence,
                syllableSpans = meta?.syllableSpans.orEmpty(),
            )
        }
        val mergedWords = RemoteRerankCoordinator.mergeRerankedIntoStratified(
            currentWords = currentWords,
            reranked = reranked,
            isSameSpan = { !it.isTailCompletion && it.consumed == request.targetConsumed },
            isLowConfidence = { it.isLowConfidence },
        )
        val merged = mergeCustomAndExtras(mergedWords, customMatches, extras)
        val interacting = (expanded && root?.panel?.isInteracting == true) ||
            (!expanded && root?.topBar?.isCandidateStripInteracting == true)
        if (interacting) {
            // Defer applying reordered candidates until the user finishes touching/scrolling/flinging
            // the expanded panel OR the collapsed top-bar candidate strip, so async PC reranks can
            // never shift chips mid-tap or cancel an active horizontal fling.
            pendingRemoteCandidates = Triple(request.epoch, request.generation, merged)
            renderTopBar(resetCandidateScroll = false)
            return
        }
        pendingRemoteCandidates = null
        candidates = merged
        if (expanded) {
            if (isT9Active) {
                root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
            } else {
                root?.panel?.setCandidates(candidateItems(includeLowConfidence = true), candidateRuby(), resetScroll = false)
            }
        }
        renderTopBar(resetCandidateScroll = false)
    }

    private fun dispatchDriftReelectOnP2pExecutor(force: Boolean = false) {
        val s = session
        if (s == null || !peerReady() || p2pExecutor.isShutdown) {
            mainHandler.post { peerLinkStateCoordinator.syncState(allowExitConnecting = true) }
            return
        }
        val e = epoch
        val gen = networkGen
        submitSafe(p2pExecutor) {
            if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) {
                mainHandler.post { peerLinkStateCoordinator.syncState(allowExitConnecting = true) }
                return@submitSafe
            }
            if (force || runCatching { s.shouldDriftReelect() }.getOrDefault(false)) {
                val ok = runCatching { s.driftReelectPeer() }.getOrDefault(false)
                drainHubUnauthorizedIfNeeded(s)
                val info = if (ok) runCatching { s.activePeerInfo() }.getOrNull() else null
                val rustCooldownMs = if (ok && info != null) 0L else runCatching { s.p2pReconnectCooldownMs().toLong() }.getOrDefault(0L)
                val failReason = if (ok && info != null) "" else runCatching { s.lastDirectFailReason(fieldClass) }.getOrDefault("")
                mainHandler.post {
                    if (e != epoch || gen != networkGen || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) {
                        peerLinkStateCoordinator.syncState(allowExitConnecting = true)
                        return@post
                    }
                    updateActivePeer(info)
                    if (ok && info != null) {
                        ImePrefs.lastPeerFailReason = ""
                        peerLinkStateCoordinator.onExternalConnected()
                    } else {
                        ImePrefs.lastPeerFailReason = failReason
                        peerLinkStateCoordinator.onPeerLost(
                            scheduleRetryIfVisible = !NetProtocolV2Ui.shouldSuppressAutoRetry(failReason),
                            rustCooldownMs = rustCooldownMs,
                        )
                        if ((force || NetProtocolV2Ui.shouldSuppressAutoRetry(failReason)) && failReason.isNotEmpty()) {
                            val hint = describeFailReasonShort(failReason)
                            if (hint.isNotEmpty()) root?.topBar?.flashStatus(hint)
                        }
                    }
                }
                if (e == epoch && gen == networkGen && !isSensitiveInput && runMode != RunMode.LOCAL_ONLY) {
                    if (ok && info != null) {
                        dispatchLinkStateBeacon(
                            s = s,
                            state = "connected",
                            channel = info.channel,
                            targetId = info.deviceIdHex,
                            failReason = "",
                            expectedEpoch = e,
                            expectedGen = gen,
                            expectedSeq = null,
                        )
                    } else {
                        dispatchLinkStateBeacon(
                            s = s,
                            state = "offline",
                            channel = "",
                            targetId = "",
                            failReason = failReason,
                            expectedEpoch = e,
                            expectedGen = gen,
                            expectedSeq = null,
                        )
                    }
                }
            } else {
                mainHandler.post { peerLinkStateCoordinator.syncState(allowExitConnecting = true) }
            }
        }
    }

    // ------------------------------------------------------------------ keys

    override fun onKey(action: KeyAction) {
        when (action) {
            is KeyAction.Letter -> onLetter(action.ch)
            is KeyAction.T9Digit -> onT9Digit(action.digit)
            KeyAction.T9One -> onT9One()
            is KeyAction.T9LockSyllable -> onT9LockSyllable(action.syllable, action.consumedDigits)
            is KeyAction.T9ConstrainSlot -> applyT9SlotConstraint(action.startDigit, action.endDigit, action.syllable)
            is KeyAction.T9ClearSlotConstraint -> clearT9SlotConstraint(action.startDigit, action.endDigit)
            KeyAction.T9ResetRailToSlot0 -> resetCollapsedT9RailToSlot0()
            KeyAction.ClearComposition -> onClearComposition()
            is KeyAction.Text -> commitSymbol(action.text)
            is KeyAction.Pair -> commitPair(action.open, action.close)
            is KeyAction.Edit -> onEdit(action.op)
            KeyAction.Backspace -> onBackspace()
            KeyAction.Space -> onSpace()
            KeyAction.Enter -> onEnter()
            KeyAction.Shift -> onShift()
            KeyAction.Separator -> onSeparator()
            KeyAction.ToggleLang -> onToggleLang()
            KeyAction.ShowNumbers -> showPanel(Panel.NUMBERS)
            KeyAction.ShowSymbols -> showPanel(Panel.SYMBOLS)
            KeyAction.ShowLetters -> showPanel(if (numberField) Panel.NUMPAD else Panel.LETTERS)
            KeyAction.MoreSymbols -> {
                family = SymbolFamily.SYMBOL
                symbolView = SymbolView.GRID
                setSection(SymbolData.CATEGORY_CODER)
                showPanel(Panel.SYMBOLS)
            }
            is KeyAction.Pick -> onPick(action.family, action.text)
            is KeyAction.Family -> onFamily(action.family)
            is KeyAction.Category -> onPickerCategory(action.index)
            is KeyAction.Block -> onBlock(action.index)
            KeyAction.ToggleCase -> {
                pinyinUpper = !pinyinUpper
                refreshSymbolLayout()
            }
            is KeyAction.HexDigit -> {
                if (hexDigits.length < 6) hexDigits.append(action.digit)
                renderTopBar()
            }
            KeyAction.HexClear -> {
                hexDigits.clear()
                renderTopBar()
            }
            KeyAction.HexInsert -> insertHex()
            KeyAction.HexClose -> setSymbolView(SymbolView.BLOCKS)
        }
    }

    override fun onBackspaceRepeat() = onBackspace(isRepeat = true)

    override fun onKeyText(text: String, from: KeyAction) {
        if (shouldRouteKeyTextToT9Separator(text, from, isT9Active, hasComposition())) {
            onT9One()
            return
        }
        if (from is KeyAction.Pick && from.family == SymbolFamily.EMOJI) {
            // A skin tone picked by long press: typed, and shown on that emoji from now on.
            val base = EmojiData.baseOf(text) ?: text
            if (!isPassword && !noPersonalizedLearning) ImePrefs.setEmojiTone(this, base, text)
            commitSymbol(text)
            if (!isPassword && !noPersonalizedLearning) ImePrefs.pushRecent(this, SymbolFamily.EMOJI, text)
            refreshSymbolLayout()
            return
        }
        when (val action = Layouts.actionForSymbol(text)) {
            is KeyAction.Pair -> commitPair(action.open, action.close)
            else -> commitSymbol(text)
        }
        // ā from a long press on a: a one-shot Shift is used up, as by any letter.
        if (from is KeyAction.Letter && shift == ShiftState.ON) {
            shift = ShiftState.OFF
            render()
        }
    }

    override fun onCursorStep(step: Int) {
        if (hasComposition()) return
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = true)
        renderTopBar()
        sendDownUpKeyEvents(if (step > 0) KeyEvent.KEYCODE_DPAD_RIGHT else KeyEvent.KEYCODE_DPAD_LEFT)
    }

    override fun onClearComposition() {
        if (!hasComposition()) return
        clearAllUndoBuffers()
        clearComposition()
        expanded = false
        render()
    }

    override fun hapticsEnabled(): Boolean = ImePrefs.haptics(this)

    override fun soundEnabled(): Boolean = ImePrefs.sound(this)

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (inputViewVisible && keyCode == KeyEvent.KEYCODE_BACK && event?.repeatCount == 0) {
            when {
                expanded -> {
                    expanded = false
                    render()
                    return true
                }
                emojiSearch -> {
                    endEmojiSearch()
                    showPanel(Panel.SYMBOLS)
                    return true
                }
                panel == Panel.SYMBOLS && symbolView == SymbolView.PICKER -> {
                    setSymbolView(pickerReturn)
                    return true
                }
                panel == Panel.SYMBOLS && symbolView == SymbolView.HEX -> {
                    setSymbolView(SymbolView.BLOCKS)
                    return true
                }
                panel != Panel.LETTERS && !(numberField && panel == Panel.NUMPAD) -> {
                    showPanel(if (numberField) Panel.NUMPAD else Panel.LETTERS)
                    return true
                }
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    private fun showPanel(next: Panel) {
        endEmojiSearch()
        commitAllComposition()
        clearPrediction(clearChain = true)
        panel = next
        syncWindowSecureFlag()
        if (next != Panel.EDIT) editSelecting = false
        if (next == Panel.SYMBOLS) {
            // Back where the panel was left, with fresh 最近 and 收藏.
            symbolLayoutCache = null
            if (symbolView == SymbolView.PICKER) symbolView = pickerReturn
            if (symbolView == SymbolView.HEX) symbolView = SymbolView.BLOCKS
            timedRender()
            scrollToSavedSection()
        } else {
            render()
        }
    }

    private fun onLetter(ch: Char) {
        dismissClipboardPill()
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = isPassword || lang == Lang.EN || emojiSearch)
        if (!emojiSearch && (isPassword || lang == Lang.EN)) {
            commitText((if (shift != ShiftState.OFF) ch.uppercaseChar() else ch).toString())
            if (shift == ShiftState.ON) {
                shift = ShiftState.OFF
                render()
            }
            return
        }
        composing.append(ch)
        updateComposition()
    }

    private fun onT9Digit(digit: Char) {
        if (!isT9Active || digit !in '2'..'9') return
        dismissClipboardPill()
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = false)
        val enteringComposing = !hasComposition()
        t9JustLocked = false
        t9ConstraintController.clearJustConstrained()
        invalidateSlotOptionsCache()
        t9Digits.append(digit)
        if (enteringComposing) {
            collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
            root?.keyboard?.scrollSideToTop()
        }
        updateComposition()
    }

    private fun onT9One() {
        if (!isT9Active || !hasComposition()) {
            commitSymbol(if (halfPunct) "," else "，")
            return
        }
        if (t9Digits.isNotEmpty() && t9Digits.last() != '\'') {
            t9JustLocked = false
            t9ConstraintController.clearJustConstrained()
            invalidateSlotOptionsCache()
            t9Digits.append('\'')
            updateComposition()
        }
    }

    private fun onT9LockSyllable(syllable: String, consumedDigits: Int) {
        if (!isT9Active || t9SidebarStale) return
        var take = consumedDigits.coerceIn(0, t9Digits.length)
        while (take < t9Digits.length && t9Digits[take] == '\'') take++
        if (take <= 0) return
        val consumedChunk = t9Digits.substring(0, take)
        val dDrop = T9ConstraintController.countPureT9Digits(consumedChunk)
        t9LockedSyllables.add(syllable)
        t9LockedDigits.add(consumedChunk)
        t9Digits.delete(0, take)
        t9JustLocked = true
        t9ConstraintController.onLeadingDigitsConsumed(dDrop)
        collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
        expandedFocusSlot = null
        invalidateSlotOptionsCache()
        // Mark sidebar stale instead of clearing it so rapid double-taps cannot re-lock stale spans
        // while keeping the rail visually stable until fresh decode lands.
        t9SidebarStale = true
        t9DisplayState.onSyllableLocked(t9LockedSyllables, t9Digits.toString())
        root?.keyboard?.scrollSideToTop()
        clearPartialComposition()
        updateComposition()
    }

    override fun onUnlockT9Syllable(index: Int) {
        if (!isT9Active || index !in t9LockedSyllables.indices) return
        val restored = StringBuilder()
        while (t9LockedSyllables.size > index) {
            t9LockedSyllables.removeAt(index)
            if (t9LockedDigits.size > index) {
                restored.append(t9LockedDigits.removeAt(index))
            }
        }
        val dAdd = T9ConstraintController.countPureT9Digits(restored)
        t9Digits.insert(0, restored)
        t9JustLocked = false
        t9ConstraintController.onLeadingDigitsPrepended(dAdd)
        collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
        expandedFocusSlot = null
        invalidateSlotOptionsCache()
        t9SidebarStale = true
        t9DisplayState.onSyllableLocked(t9LockedSyllables, t9Digits.toString())
        root?.keyboard?.scrollSideToTop()
        clearPartialComposition()
        updateComposition()
    }

    private fun applyT9SlotConstraint(startDigit: Int, endDigit: Int, syllable: String) {
        if (!isT9Active || !hasComposition()) return
        val changed = t9ConstraintController.applyConstraint(startDigit, endDigit, syllable)
        if (!changed) return
        t9JustLocked = false
        if (expanded) {
            expandedSingleCharTab = false
            expandedFocusSlot = startDigit to endDigit
        } else {
            val ordinal = (collapsedRailTarget as? CollapsedRailTarget.SlotInterval)?.slotOrdinal
                ?: currentT9PillSlots().firstOrNull { it.startDigit == startDigit }?.slotOrdinal
                ?: (t9LockedSyllables.size + 1)
            collapsedRailTarget = CollapsedRailTarget.SlotInterval(startDigit, endDigit, ordinal)
        }
        // 0ms optimistic full-pool filter (including soft-folded exact sentences, strictly excluding
        // Tier-1 tail completions from hijacking #1 during out-of-pool rescue).
        val active = t9ConstraintController.activeConstraints
        val optimistic = T9ConstraintController.filterOptimisticPool(
            candidates = candidates,
            constraints = active,
            isExtra = { it.extra },
            isTailCompletion = { it.isTailCompletion },
            consumedOf = { it.consumed },
            spansOf = { it.syllableSpans },
            clearLowConfidence = { it.copy(isLowConfidence = false) },
        )
        if (optimistic != null) {
            candidates = optimistic
            val leadPy = optimistic
                .firstOrNull { !it.isTailCompletion && it.consumed == 0 }
                ?.pinyin
                .orEmpty()
                .trim()
            if (leadPy.isNotEmpty()) {
                t9DisplayState.onDecodeResult(t9LockedSyllables, t9Digits.toString(), leadPy.replace(' ', '\''))
            }
        }
        syncInlineComposing()
        scheduleDecode()
        render(resetCandidateScroll = true)
    }

    private fun clearT9SlotConstraint(startDigit: Int, endDigit: Int) {
        if (!isT9Active || !hasComposition()) return
        if (!t9ConstraintController.removeConstraintOverlapping(startDigit, endDigit)) return
        t9JustLocked = false
        invalidateSlotOptionsCache()
        scheduleDecode()
        render(resetCandidateScroll = false)
    }

    private fun resetCollapsedT9RailToSlot0() {
        if (collapsedRailTarget == CollapsedRailTarget.Slot0Prefix) return
        collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
        if (!expanded) {
            root?.showKeys(currentLayout())
            renderTopBar(resetCandidateScroll = false)
        }
    }

    override fun onT9SyllablePillClick(pill: TopBar.T9SyllablePill) {
        if (!isT9Active || !hasComposition()) return
        if (pill.isLocked) {
            clearT9SlotConstraint(pill.startDigit, pill.endDigit)
            return
        }
        if (expanded) {
            expandedSingleCharTab = false
            expandedFocusSlot = pill.startDigit to pill.endDigit
            querySlotOptionsAsync(pill.startDigit, pill.endDigit)
            root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
            renderTopBar(resetCandidateScroll = false)
            return
        }
        val cur = collapsedRailTarget
        if (cur is CollapsedRailTarget.SlotInterval &&
            cur.startDigit == pill.startDigit &&
            cur.endDigit == pill.endDigit
        ) {
            resetCollapsedT9RailToSlot0()
            return
        }
        collapsedRailTarget = CollapsedRailTarget.SlotInterval(pill.startDigit, pill.endDigit, pill.slotOrdinal)
        querySlotOptionsAsync(pill.startDigit, pill.endDigit)
        root?.showKeys(currentLayout())
        renderTopBar(resetCandidateScroll = false)
    }

    override fun onExpandedT9SelectOption(startDigit: Int, endDigit: Int, syllable: String) {
        applyT9SlotConstraint(startDigit, endDigit, syllable)
    }

    override fun onExpandedT9ClearSlotConstraint(startDigit: Int, endDigit: Int) {
        clearT9SlotConstraint(startDigit, endDigit)
    }

    override fun onExpandedT9ToggleSingleCharTab(enabled: Boolean) {
        if (!isT9Active || !expanded) return
        if (expandedSingleCharTab == enabled) return
        expandedSingleCharTab = enabled
        if (!enabled) expandedSingleCharPinyin = null
        root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
    }

    override fun onExpandedT9SelectSingleCharPinyin(pinyin: String?) {
        if (!isT9Active || !expanded || !expandedSingleCharTab) return
        expandedSingleCharPinyin = pinyin
        root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
    }

    private fun commitSymbol(text: String) {
        val ic = currentInputConnection
        val committed = CommitSymbolTransaction.execute(
            text = text,
            hasComposition = hasComposition(),
            beginBatchEdit = { ic?.beginBatchEdit() },
            endBatchEdit = { ic?.endBatchEdit() },
            commitComposition = { commitAllComposition() },
            clearAllUndoBuffers = { clearAllUndoBuffers() },
            resetEnglishSpace = { lastEnglishSpaceAtElapsed = 0L },
            clearPredictionChain = { clearPrediction(clearChain = true) },
            commitSymbolText = { commitText(it) },
        )
        if (committed) render()
    }

    private fun commitPair(open: String, close: String) {
        if (hasComposition()) commitAllComposition()
        clearAllUndoBuffers()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = true)
        val ic = currentInputConnection ?: return
        ic.beginBatchEdit()
        ic.commitText(open, 1)
        // 0 keeps the cursor before the closing half.
        ic.commitText(close, 0)
        ic.endBatchEdit()
        render()
    }

    private fun onBackspace(isRepeat: Boolean = false) {
        if (isRepeat) {
            clearAllUndoBuffers()
        }
        if (panel == Panel.SYMBOLS && symbolView == SymbolView.HEX) {
            if (hexDigits.isNotEmpty()) hexDigits.deleteCharAt(hexDigits.length - 1)
            renderTopBar()
            return
        }
        if (t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()) {
            clearPartialComposition()
            // Single-tap Backspace immediately after applying a T9 slot constraint atomically undoes
            // that constraint without deleting any typed digit (Iron Rule #6).
            if (t9ConstraintController.undoLastConstraintIfJustConstrained(isRepeat = isRepeat)) {
                t9JustLocked = false
                invalidateSlotOptionsCache()
                scheduleDecode()
                render(resetCandidateScroll = false)
                return
            }
            val prevLockedCount = t9LockedSyllables.size
            if (t9JustLocked && t9LockedSyllables.isNotEmpty()) {
                t9LockedSyllables.removeAt(t9LockedSyllables.size - 1)
                val restored = if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(t9LockedDigits.size - 1) else ""
                val dAdd = T9ConstraintController.countPureT9Digits(restored)
                t9Digits.insert(0, restored)
                t9ConstraintController.onLeadingDigitsPrepended(dAdd)
                t9JustLocked = false
            } else if (t9Digits.isNotEmpty()) {
                t9Digits.deleteCharAt(t9Digits.length - 1)
                val remPure = T9ConstraintController.countPureT9Digits(t9Digits)
                t9ConstraintController.onDigitsTrimmedTo(remPure)
                val curRail = collapsedRailTarget
                if (curRail is CollapsedRailTarget.SlotInterval && curRail.endDigit > remPure) {
                    collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
                }
                val curExp = expandedFocusSlot
                if (curExp != null && curExp.second > remPure) {
                    expandedFocusSlot = null
                }
                invalidateSlotOptionsCache()
                t9JustLocked = false
            } else if (t9LockedSyllables.isNotEmpty()) {
                t9LockedSyllables.removeAt(t9LockedSyllables.size - 1)
                val restored = if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(t9LockedDigits.size - 1) else ""
                val dAdd = T9ConstraintController.countPureT9Digits(restored)
                t9Digits.insert(0, restored)
                t9ConstraintController.onLeadingDigitsPrepended(dAdd)
                t9JustLocked = false
            }
            if (t9LockedSyllables.size != prevLockedCount) {
                t9SidebarStale = true
                collapsedRailTarget = CollapsedRailTarget.Slot0Prefix
                expandedFocusSlot = null
                invalidateSlotOptionsCache()
                t9DisplayState.onSyllableLocked(t9LockedSyllables, t9Digits.toString())
                root?.keyboard?.scrollSideToTop()
            }
            updateComposition()
            return
        }
        if (composing.isNotEmpty()) {
            clearPartialComposition()
            composing.deleteCharAt(composing.length - 1)
            updateComposition()
            return
        }
        lastEnglishSpaceAtElapsed = 0L
        val nowMs = SystemClock.elapsedRealtime()
        // 1. Iron Rule #6: automatic text replacement undo (e.g. English double-space ". " -> " ")
        // is ALWAYS enabled in non-password fields, independent of the pinyin-restore preference.
        if (!isPassword && !isRepeat) {
            val autoUndone = autoReplaceUndoBuffer.consumeIfMatching(
                textBeforeCursor = textBeforeCursor(),
                nowMs = nowMs,
                isRepeat = false,
            )
            if (autoUndone != null) {
                composedUndoBuffer.clear()
                ownCommitPendingCount += 1
                lastCommitTextLen = 0
                lastCommitAtElapsed = nowMs
                val ic = currentInputConnection
                clearPrediction(clearChain = true)
                if (ic != null) {
                    ic.beginBatchEdit()
                    ic.deleteSurroundingText(autoUndone.committedText.length, 0)
                    if (autoUndone.restoreLiteralText.isNotEmpty()) {
                        ic.commitText(autoUndone.restoreLiteralText, 1)
                    }
                    ic.endBatchEdit()
                }
                renderTopBar()
                return
            }
        }
        // 2. Opt-in (default OFF) short-window composed-pinyin restore; blocked on repeat & sensitive fields.
        val undoPinyinEnabled = ImePrefs.backspaceRestoresPinyin(this)
        if (!isSensitiveInput && !isRepeat && undoPinyinEnabled) {
            val undone = composedUndoBuffer.consumeIfMatching(
                textBeforeCursor = textBeforeCursor(),
                nowMs = nowMs,
                enabled = true,
                isSensitiveInput = false,
                isRepeat = false,
            )
            if (undone != null && undone.restoresComposition) {
                ownCommitPendingCount += 1
                lastCommitTextLen = 0
                lastCommitAtElapsed = nowMs
                val ic = currentInputConnection
                clearPrediction(clearChain = true)
                clearComposition(clearInline = false)
                if (undone.restoreComposing26.isNotEmpty()) {
                    composing.append(undone.restoreComposing26)
                } else {
                    t9LockedSyllables.addAll(undone.restoreT9LockedSyllables)
                    t9LockedDigits.addAll(undone.restoreT9LockedDigits)
                    t9Digits.append(undone.restoreT9Digits)
                    t9ConstraintController.restore(undone.restoreT9Constraints)
                    t9JustLocked = false
                    if (undone.restoreT9PinyinDisplay.isNotEmpty()) {
                        t9DisplayState.onDecodeResult(
                            undone.restoreT9LockedSyllables,
                            undone.restoreT9Digits,
                            undone.restoreT9PinyinDisplay,
                        )
                    }
                }
                // Keep delete + restored setComposingText inside a single batch edit so the
                // host editor does not emit an intermediate non-composing selection event.
                if (ic != null) {
                    ic.beginBatchEdit()
                    ic.deleteSurroundingText(undone.committedText.length, 0)
                    syncInlineComposing()
                    ic.endBatchEdit()
                }
                updateComposition()
                return
            }
        } else {
            composedUndoBuffer.clear()
        }
        clearPrediction(clearChain = true)
        renderTopBar()
        sendDownUpKeyEvents(KeyEvent.KEYCODE_DEL)
    }

    private fun onSpace() {
        if (hasComposition()) {
            lastEnglishSpaceAtElapsed = 0L
            ensureLatestDecodedSync()
            pickCandidate(0)
            return
        }
        // Anti-misfire contract: Space strictly types a literal space and dismisses prediction.
        if (predictionCandidates.isNotEmpty() || lastCommittedPrev1.isNotEmpty()) {
            clearPrediction(clearChain = true)
            renderTopBar()
        }
        if (!isPassword && lang == Lang.EN && panel == Panel.LETTERS && ImePrefs.doubleSpacePeriod(this)) {
            val now = SystemClock.elapsedRealtime()
            if (DoubleSpacePeriodHelper.shouldTrigger(now, lastEnglishSpaceAtElapsed, textBeforeCursor())) {
                val ic = currentInputConnection
                if (ic != null) {
                    ic.beginBatchEdit()
                    ic.deleteSurroundingText(1, 0)
                    ic.commitText(". ", 1)
                    ic.endBatchEdit()
                }
                lastEnglishSpaceAtElapsed = 0L
                composedUndoBuffer.clear()
                ownCommitPendingCount += 1
                lastCommitTextLen = 1
                lastCommitAtElapsed = now
                // Iron Rule #6: always keep auto-replacement reversible by a single Backspace tap.
                autoReplaceUndoBuffer.record(
                    committedText = ". ",
                    restoreLiteralText = " ",
                    nowMs = now,
                )
                refreshAutoCaps()
                return
            }
            lastEnglishSpaceAtElapsed = now
        } else {
            lastEnglishSpaceAtElapsed = 0L
        }
        clearAllUndoBuffers()
        commitText(" ")
    }

    private fun onEnter() {
        lastEnglishSpaceAtElapsed = 0L
        clearAllUndoBuffers()
        if (emojiSearch) {
            // Enter takes the first emoji found, or with nothing typed goes back to the emoji panel.
            if (hasComposition()) {
                ensureLatestDecodedSync()
                pickCandidate(0)
            } else {
                showPanel(Panel.SYMBOLS)
            }
            return
        }
        if (hasComposition()) {
            // Enter while composing types decoded letters when valid, else falls back to raw T9 digits.
            ensureLatestDecodedSync(forCommit = true)
            val rawOut = if (composing.isNotEmpty()) {
                composing.toString().replace("'", "")
            } else {
                t9CommitRawText()
            }
            commitText(rawOut)
            clearComposition()
            clearPrediction(clearChain = true)
            updateComposition()
            return
        }
        if (predictionCandidates.isNotEmpty() || lastCommittedPrev1.isNotEmpty()) {
            clearPrediction(clearChain = true)
            renderTopBar()
        }
        val ic = currentInputConnection ?: return
        if (enterIsAction) ic.performEditorAction(enterAction) else sendDownUpKeyEvents(KeyEvent.KEYCODE_ENTER)
    }

    private fun onShift() {
        val now = SystemClock.uptimeMillis()
        shift = when (shift) {
            ShiftState.OFF -> ShiftState.ON
            ShiftState.ON -> if (now - lastShiftTap < DOUBLE_TAP_MS) ShiftState.LOCKED else ShiftState.OFF
            ShiftState.LOCKED -> ShiftState.OFF
        }
        lastShiftTap = now
        render()
    }

    private fun onSeparator() {
        if (composing.isEmpty() || composing.last() == '\'') return
        composing.append('\'')
        updateComposition()
    }

    private fun onToggleLang() {
        if (isPassword) return
        endEmojiSearch()
        clearPrediction(clearChain = true)
        if (hasComposition()) {
            ensureLatestDecodedSync(forCommit = true)
            val rawOut = if (composing.isNotEmpty()) {
                composing.toString().replace("'", "")
            } else {
                t9CommitRawText()
            }
            commitText(rawOut)
            clearComposition()
        }
        lang = if (lang == Lang.ZH) Lang.EN else Lang.ZH
        preferredLang = lang
        shift = ShiftState.OFF
        refreshAutoCaps()
        updateComposition()
    }

    private fun onEdit(op: EditOp) {
        clearPrediction(clearChain = true)
        renderTopBar()
        val ic = currentInputConnection ?: return
        when (op) {
            EditOp.LEFT -> sendNav(KeyEvent.KEYCODE_DPAD_LEFT)
            EditOp.RIGHT -> sendNav(KeyEvent.KEYCODE_DPAD_RIGHT)
            EditOp.UP -> sendNav(KeyEvent.KEYCODE_DPAD_UP)
            EditOp.DOWN -> sendNav(KeyEvent.KEYCODE_DPAD_DOWN)
            EditOp.HOME -> sendNav(KeyEvent.KEYCODE_MOVE_HOME)
            EditOp.END -> sendNav(KeyEvent.KEYCODE_MOVE_END)
            EditOp.SELECT -> {
                editSelecting = !editSelecting
                render()
            }
            EditOp.SELECT_ALL -> ic.performContextMenuAction(android.R.id.selectAll)
            EditOp.COPY -> ic.performContextMenuAction(android.R.id.copy)
            EditOp.CUT -> ic.performContextMenuAction(android.R.id.cut)
            EditOp.PASTE -> ic.performContextMenuAction(android.R.id.paste)
        }
    }

    /** Arrow and Home/End keys, with Shift held while 选择 is on so they extend the selection. */
    private fun sendNav(code: Int) {
        val ic = currentInputConnection ?: return
        val meta = if (editSelecting) KeyEvent.META_SHIFT_ON or KeyEvent.META_SHIFT_LEFT_ON else 0
        val now = SystemClock.uptimeMillis()
        ic.sendKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_DOWN, code, 0, meta))
        ic.sendKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_UP, code, 0, meta))
    }

    // ------------------------------------------------------------------ symbol panel

    private fun symbolLayout(): KeyboardLayout {
        symbolLayoutCache?.let { return it }
        val land = isLandscape()
        val layout = when (family) {
            SymbolFamily.EMOJI -> Layouts.emoji(emojiGroups(), if (land) 16 else 8)
            SymbolFamily.KAOMOJI -> Layouts.kaomoji(kaomojiGroups(), if (land) 6 else 3)
            SymbolFamily.SYMBOL -> when (symbolView) {
                SymbolView.GRID -> Layouts.symbols(
                    symbolTabs,
                    ImePrefs.favorites(this),
                    ImePrefs.recent(this, SymbolFamily.SYMBOL),
                    pinyinUpper,
                    if (land) 12 else 6,
                )
                SymbolView.PICKER -> Layouts.symbolPicker(
                    SymbolData.CATEGORIES.map { it.name },
                    if (pickerReturn == SymbolView.BLOCKS) SymbolData.CATEGORY_BLOCKS else sections[SymbolFamily.SYMBOL.ordinal],
                    if (land) 8 else 6,
                )
                SymbolView.BLOCKS -> {
                    val block = SymbolData.BLOCKS[blockIndex]
                    val chars = charsOf(blockIndex)
                    Layouts.blocks(
                        SymbolData.BLOCKS.map { it.name },
                        blockIndex,
                        "%s · U+%04X–%04X · 共 %d 个".format(block.name, block.start, block.end, chars.size),
                        chars,
                        if (land) 10 else 5,
                    )
                }
                SymbolView.HEX -> Layouts.hexPad()
            }
        }
        symbolLayoutCache = layout
        return layout
    }

    /** Rebuilds the current symbol layout in place; the grid keeps its scroll position. */
    private fun refreshSymbolLayout() {
        symbolLayoutCache = null
        timedRender()
    }

    /** render(), with its time in the debug log (`adb shell setprop log.tag.CnimeIme DEBUG`). */
    private fun timedRender() {
        val started = SystemClock.elapsedRealtimeNanos()
        render()
        if (Log.isLoggable(TAG, Log.DEBUG)) {
            val ms = (SystemClock.elapsedRealtimeNanos() - started) / 1_000_000.0
            Log.d(TAG, "symbol panel %s/%s built and laid out in %.1f ms".format(family, symbolView, ms))
        }
    }

    private fun emojiGroups(): List<Pair<String, List<KeySpec>>> {
        val tones = ImePrefs.emojiTones(this)
        fun cell(shown: String): KeySpec {
            val item = EmojiData.itemOf(shown)
            val choices = if (item == null || item.tones.isEmpty()) emptyList() else listOf(item.emoji) + item.tones
            return Layouts.emojiCell(shown, choices)
        }
        val groups = EmojiData.groups(this)
        val recent = ImePrefs.recent(this, SymbolFamily.EMOJI).filter { EmojiData.canDraw(it) }.map { cell(it) }
        return listOf((if (recent.isEmpty()) "最近 · 用过的表情会出现在这里" else "最近") to recent) +
            groups.map { g -> g.name to g.items.map { cell(tones[it.emoji]?.takeIf { t -> t in it.tones } ?: it.emoji) } }
    }

    private fun emojiTabIcons(): List<String> = listOf("最近") + EmojiData.groups(this).map { it.icon }

    private fun kaomojiGroups(): List<Pair<String, List<String>>> {
        val recent = ImePrefs.recent(this, SymbolFamily.KAOMOJI)
        val groups = SymbolData.KAOMOJI.map { it.name to it.items }
        return if (recent.isEmpty()) groups else listOf("最近" to recent) + groups
    }

    /** A Unicode block's characters this phone can show, without controls, spaces or combining marks. */
    private fun charsOf(index: Int): List<String> = blockChars.getOrPut(index) {
        val block = SymbolData.BLOCKS[index]
        (block.start..block.end).filter { cp ->
            val type = Character.getType(cp)
            Character.isDefined(cp) && !Character.isISOControl(cp) && !Character.isWhitespace(cp) && !Character.isSpaceChar(cp) &&
                type != Character.FORMAT.toInt() && type != Character.NON_SPACING_MARK.toInt() &&
                type != Character.ENCLOSING_MARK.toInt() && type != Character.COMBINING_SPACING_MARK.toInt() &&
                EmojiData.canDraw(String(Character.toChars(cp)))
        }.map { String(Character.toChars(it)) }
    }

    private fun renderSymbolBar(bar: TopBar) {
        val section = sections[family.ordinal]
        when (family) {
            SymbolFamily.EMOJI -> bar.showEmojiTabs(emojiTabIcons(), section)
            SymbolFamily.KAOMOJI -> bar.showSymbolTabs(kaomojiGroups().map { it.first }, section, withAll = false, allOpen = false)
            SymbolFamily.SYMBOL -> when (symbolView) {
                SymbolView.GRID -> bar.showSymbolTabs(symbolTabs.map { it.name }, section, withAll = true, allOpen = false)
                SymbolView.PICKER -> bar.showSymbolTabs(symbolTabs.map { it.name }, section, withAll = true, allOpen = true)
                SymbolView.BLOCKS -> {
                    val ch = codeChar ?: charsOf(blockIndex).firstOrNull().orEmpty()
                    if (ch.isEmpty()) {
                        bar.showCodeInfo("U+", "", "", editing = false, canInsert = false)
                    } else {
                        bar.showCodeInfo("U+%04X".format(ch.codePointAt(0)), ch, nameOf(ch), editing = false, canInsert = true)
                    }
                }
                SymbolView.HEX -> {
                    val cp = hexCodePoint()
                    val ch = cp?.let { String(Character.toChars(it)) }
                    bar.showCodeInfo(
                        "U+$hexDigits▏",
                        ch.orEmpty(),
                        ch?.let { nameOf(it) } ?: "输入十六进制码位，如 2192",
                        editing = true,
                        canInsert = ch != null,
                    )
                }
            }
        }
    }

    /** CLDR's Chinese name (向右的箭头), else the Unicode name (RIGHTWARDS ARROW). */
    private fun nameOf(text: String): String =
        EmojiData.nameOf(this, text)
            ?: text.takeIf { it.codePointCount(0, it.length) == 1 }?.let { Character.getName(it.codePointAt(0)) }
            ?: ""

    private fun hexCodePoint(): Int? {
        if (hexDigits.isEmpty()) return null
        val cp = hexDigits.toString().toIntOrNull(16) ?: return null
        if (!Character.isValidCodePoint(cp) || cp in 0xD800..0xDFFF) return null
        if (!Character.isDefined(cp) || Character.isISOControl(cp)) return null
        return cp
    }

    private fun insertHex() {
        val cp = hexCodePoint() ?: return
        val text = String(Character.toChars(cp))
        commitSymbol(text)
        if (!isPassword && !noPersonalizedLearning) ImePrefs.pushRecent(this, SymbolFamily.SYMBOL, text)
        codeChar = text
    }

    private fun onPick(from: SymbolFamily, text: String) {
        when (from) {
            SymbolFamily.EMOJI, SymbolFamily.KAOMOJI -> commitSymbol(text)
            SymbolFamily.SYMBOL -> when (val action = Layouts.actionForSymbol(text)) {
                is KeyAction.Pair -> commitPair(action.open, action.close)
                else -> commitSymbol(text)
            }
        }
        if (!isPassword && !noPersonalizedLearning) ImePrefs.pushRecent(this, from, text)
        if (from == SymbolFamily.SYMBOL && symbolView == SymbolView.BLOCKS) {
            codeChar = text
            renderTopBar()
        }
    }

    private fun onFamily(next: SymbolFamily) {
        if (next == family) {
            // 符号 again from 全部分区 or the picker: back to the category grid.
            if (next == SymbolFamily.SYMBOL && symbolView != SymbolView.GRID) {
                setSymbolView(SymbolView.GRID)
                scrollToSavedSection()
            }
            return
        }
        family = next
        ImePrefs.setSymbolFamily(this, next)
        if (symbolView == SymbolView.PICKER) symbolView = pickerReturn
        if (symbolView == SymbolView.HEX) symbolView = SymbolView.BLOCKS
        refreshSymbolLayout()
        scrollToSavedSection()
    }

    private fun setSymbolView(view: SymbolView) {
        symbolView = view
        refreshSymbolLayout()
    }

    private fun setSection(index: Int) {
        sections[family.ordinal] = index
        ImePrefs.setSymbolSection(this, family, index)
    }

    private fun scrollToSavedSection() {
        if (family == SymbolFamily.SYMBOL && symbolView != SymbolView.GRID) return
        root?.keyboard?.scrollToSection(sections[family.ordinal])
    }

    private fun onPickerCategory(index: Int) {
        if (index == SymbolData.CATEGORY_BLOCKS) {
            codeChar = null
            setSymbolView(SymbolView.BLOCKS)
            return
        }
        setSection(index)
        setSymbolView(SymbolView.GRID)
        root?.keyboard?.scrollToSection(index)
    }

    private fun onBlock(index: Int) {
        if (index == blockIndex) return
        blockIndex = index
        codeChar = null
        refreshSymbolLayout()
        root?.keyboard?.scrollMainToTop()
    }

    override fun onSectionScrolled(index: Int) {
        if (panel != Panel.SYMBOLS) return
        setSection(index)
        root?.topBar?.selectTab(index)
    }

    override fun onSymbolCategory(index: Int) {
        if (panel != Panel.SYMBOLS) return
        setSection(index)
        if (family == SymbolFamily.SYMBOL && symbolView != SymbolView.GRID) {
            setSymbolView(SymbolView.GRID)
        } else {
            root?.topBar?.selectTab(index)
        }
        root?.keyboard?.scrollToSection(index)
    }

    override fun onSymbolPicker() {
        if (panel != Panel.SYMBOLS || family != SymbolFamily.SYMBOL) return
        if (symbolView == SymbolView.PICKER) {
            setSymbolView(pickerReturn)
            scrollToSavedSection()
        } else {
            pickerReturn = if (symbolView == SymbolView.HEX) SymbolView.BLOCKS else symbolView
            setSymbolView(SymbolView.PICKER)
        }
    }

    override fun onEmojiSearch() {
        if (panel != Panel.SYMBOLS) return
        emojiSearch = true
        panel = Panel.LETTERS
        clearComposition()
        expanded = false
        render()
    }

    override fun onCodeChip() {
        if (panel != Panel.SYMBOLS) return
        if (symbolView == SymbolView.HEX) {
            setSymbolView(SymbolView.BLOCKS)
        } else {
            hexDigits.clear()
            setSymbolView(SymbolView.HEX)
        }
    }

    override fun onCodeInsert() {
        if (panel != Panel.SYMBOLS) return
        if (symbolView == SymbolView.HEX) {
            insertHex()
        } else {
            val ch = codeChar ?: charsOf(blockIndex).firstOrNull() ?: return
            onPick(SymbolFamily.SYMBOL, ch)
        }
    }

    /** Long press on a symbol: its code points and name, 收藏 / 取消收藏, 复制. */
    override fun keyMenu(action: KeyAction): PopupOverlay.Menu? {
        val pick = action as? KeyAction.Pick ?: return null
        if (pick.family != SymbolFamily.SYMBOL) return null
        val text = pick.text
        val codes = text.codePoints().toArray().joinToString(" ") { "U+%04X".format(it) }
        val title = listOf(codes, nameOf(text)).filter { it.isNotEmpty() }.joinToString(" · ")
        val favorite = text in ImePrefs.favorites(this)
        return PopupOverlay.Menu(
            title,
            listOf(
                PopupOverlay.MenuItem(if (favorite) "取消收藏" else "收藏", text),
                PopupOverlay.MenuItem("复制", text),
            ),
        )
    }

    override fun onKeyMenuPicked(action: KeyAction, index: Int) {
        val pick = action as? KeyAction.Pick ?: return
        when (index) {
            0 -> {
                if (!isPassword) {
                    ImePrefs.toggleFavorite(this, pick.text)
                    // 收藏 sits at the top of 常用.
                    if (symbolView == SymbolView.GRID) refreshSymbolLayout()
                }
            }
            1 -> copyToClipboard(pick.text)
        }
    }

    private fun copyToClipboard(text: String) {
        val cm = getSystemService(ClipboardManager::class.java) ?: return
        cm.setPrimaryClip(ClipData.newPlainText("cnime", text))
        // Android 13 and later confirm a copy themselves.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) Toast.makeText(this, "已复制", Toast.LENGTH_SHORT).show()
    }

    // ------------------------------------------------------------------ top bar and candidate panel

    override fun onCandidatePicked(index: Int) = pickCandidate(index)

    override fun onPredictionPicked(index: Int) {
        val item = predictionCandidates.getOrNull(index) ?: return
        if (isPassword) {
            clearPrediction(clearChain = true)
            renderTopBar()
            return
        }
        val leftBefore = textBeforeCursor()
        ownCommitPendingCount += 1
        lastCommitTextLen = item.text.length
        lastCommitAtElapsed = SystemClock.elapsedRealtime()
        commitText(item.text)
        clearPrediction(clearChain = false)
        onChineseWordCommitted(item.text, leftBefore + item.text)
        renderTopBar()
    }

    override fun onPredictionDismiss() {
        clearPrediction(clearChain = true)
        renderTopBar()
    }

    override fun onClipboardPillPaste() {
        val entry = clipboardPillEntry ?: return
        dismissClipboardPill()
        if (isPassword) {
            renderTopBar()
            return
        }
        clearPrediction(clearChain = true)
        commitText(entry.text)
        renderTopBar()
    }

    override fun onClipboardPillDismiss() {
        dismissClipboardPill()
        renderTopBar()
    }

    // ------------------------------------------------------------------ clipboard sync & panel

    private fun localDeviceName(): String {
        val model = Build.MODEL?.trim().orEmpty()
        return model.ifEmpty { "Android" }.take(32)
    }

    private fun registerClipboardMonitor() {
        val cm = getSystemService(ClipboardManager::class.java) ?: return
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            onSystemPrimaryClipChanged(cm)
        }
        if (runCatching { cm.addPrimaryClipChangedListener(listener) }.isSuccess) {
            clipboardListener = listener
        }
    }

    /**
     * Android 12+ zero-Toast clipboard observer (spec 05 §2.4):
     * Inspects `primaryClipDescription` FIRST (never triggers the system paste Toast), even when
     * the input view is hidden, so sensitive clip timestamps are always tombstoned.
     * Skips password fields, sensitive wall-clock windows, unknown/pre-guard timestamps,
     * `EXTRA_IS_SENSITIVE`, non-text MIME, and duplicate timestamps before calling `primaryClip`.
     */
    private fun onSystemPrimaryClipChanged(cm: ClipboardManager) {
        val nowElapsed = SystemClock.elapsedRealtime()
        val nowUnix = System.currentTimeMillis()
        val desc = runCatching { cm.primaryClipDescription }.getOrNull() ?: return
        val ts = desc.timestamp
        val isSensitive = desc.extras?.getBoolean(EXTRA_IS_SENSITIVE_KEY, false) == true
        if (!privacyGuard.canObserveClipDescription(
                nowElapsedMs = nowElapsed,
                nowUnixMs = nowUnix,
                clipTimestampUnixMs = ts,
                isClipSensitive = isSensitive,
            )
        ) {
            return
        }
        if (!inputViewVisible && !ImePrefs.clipboardSync(this)) {
            return
        }
        val isText = desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN) ||
            desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)
        if (!isText) return
        if (ts > 0L && ts == lastHandledClipTs) return
        lastHandledClipTs = ts

        val clip = runCatching { cm.primaryClip }.getOrNull() ?: return
        if (clip.itemCount <= 0) return
        val text = runCatching { clip.getItemAt(0)?.coerceToText(this)?.toString() }.getOrNull().orEmpty()
        if (text.isEmpty() || text.toByteArray(StandardCharsets.UTF_8).size > KeystoreClipboardStore.MAX_SINGLE_TEXT_BYTES) {
            return
        }
        val sha = KeystoreClipboardStore.sha384Hex(text)
        if (sha.equals(lastLocalCopyGuardSha, ignoreCase = true) &&
            SystemClock.elapsedRealtime() - lastLocalCopyGuardAt < LOCAL_COPY_ANTI_LOOP_MS
        ) {
            return
        }
        val syncOn = ImePrefs.clipboardSync(this)
        val cls = fieldClass
        val devName = localDeviceName()
        submitSafe(userDataExecutor) {
            if (!privacyGuard.canObserveClipDescription(
                    nowElapsedMs = SystemClock.elapsedRealtime(),
                    nowUnixMs = System.currentTimeMillis(),
                    clipTimestampUnixMs = ts,
                    isClipSensitive = false,
                )
            ) {
                return@submitSafe
            }
            val saved = runCatching {
                clipboardStore.upsert(
                    text = text,
                    source = ClipboardEntry.SOURCE_LOCAL,
                    originDeviceName = "本机",
                    createdUnixMs = System.currentTimeMillis(),
                    sha384Hex = sha,
                )
            }.getOrNull()
            if (saved != null) {
                val all = runCatching { clipboardStore.loadEntries() }.getOrDefault(emptyList())
                mainHandler.post {
                    clipboardEntries = all
                    if (panel == Panel.CLIPBOARD && !isPassword) render()
                }
            }
        }
        val s = session
        if (syncOn && s != null && peerReady()) {
            submitSafe(p2pExecutor) {
                if (!privacyGuard.canObserveClipDescription(
                        nowElapsedMs = SystemClock.elapsedRealtime(),
                        nowUnixMs = System.currentTimeMillis(),
                        clipTimestampUnixMs = ts,
                        isClipSensitive = false,
                    ) ||
                    !ImePrefs.clipboardSync(this)
                ) {
                    return@submitSafe
                }
                runCatching { s.pushClipboardTextToPeer(cls, devName, text) }
                drainHubUnauthorizedIfNeeded(s)
            }
        }
    }

    private fun scheduleClipboardPoll() {
        mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
        mainHandler.postDelayed(pollIncomingClipboardRunnable, CLIPBOARD_POLL_INTERVAL_MS)
    }

    private fun pullLatestClipboardAsync(s: MobileImeSession) {
        val cls = fieldClass
        val lastSha = runCatching { clipboardStore.latestSha384Hex() }.getOrDefault("")
        val item = runCatching { s.pullLatestClipboardFromPeer(cls, lastSha) }.getOrNull() ?: return
        handleIncomingRemoteClipboardItem(item)
    }

    /**
     * Locked product decision: PC -> Android clipboard delivery writes ONLY into Keystore encrypted
     * history and raises the 15-second TopBar paste pill. NEVER overwrites Android system clipboard.
     */
    private fun handleIncomingRemoteClipboardItem(item: ClipboardSyncItemFfi) {
        if (isSensitiveInput || !ImePrefs.clipboardSync(this)) return
        val clampedTs = ClipboardSecurityPolicy.clampRemoteTimestampMs(
            remoteUnixMs = item.createdUnixMs,
            nowMs = System.currentTimeMillis(),
        )
        val saved = runCatching {
            clipboardStore.upsert(
                text = item.text,
                source = ClipboardEntry.SOURCE_REMOTE_PC,
                originDeviceName = item.originDeviceName,
                createdUnixMs = clampedTs,
                sha384Hex = item.sha384Hex,
                id = item.itemId,
            )
        }.getOrNull() ?: return
        val all = runCatching { clipboardStore.loadEntries() }.getOrDefault(emptyList())
        mainHandler.post {
            if (isSensitiveInput || !ImePrefs.clipboardSync(this)) return@post
            clipboardEntries = all
            if (panel == Panel.CLIPBOARD) {
                render()
            } else {
                showClipboardPill(saved)
            }
        }
    }

    private fun showClipboardPill(entry: ClipboardEntry) {
        clipboardPillEntry = entry
        mainHandler.removeCallbacks(clearClipboardPillRunnable)
        mainHandler.postDelayed(clearClipboardPillRunnable, CLIPBOARD_PILL_TTL_MS)
        renderTopBar()
    }

    private fun dismissClipboardPill() {
        mainHandler.removeCallbacks(clearClipboardPillRunnable)
        clipboardPillEntry = null
    }

    private fun formatClipboardPill(entry: ClipboardEntry): String {
        val preview = entry.text.replace('\r', ' ').replace('\n', ' ').trim()
        val clipped = if (preview.length <= 18) preview else preview.take(18) + "…"
        return "📋 ${shortPeerName(entry.originDeviceName)} · $clipped"
    }

    private fun openClipboardPanel() {
        if (isPassword) return
        dismissClipboardPill()
        if (panel == Panel.CLIPBOARD) {
            showPanel(if (numberField) Panel.NUMPAD else Panel.LETTERS)
            return
        }
        submitSafe(userDataExecutor) {
            val loaded = runCatching { clipboardStore.loadEntries() }.getOrDefault(emptyList())
            mainHandler.post {
                if (isPassword) return@post
                clipboardEntries = loaded
                showPanel(Panel.CLIPBOARD)
            }
        }
    }

    override fun onClipboardCommit(entry: ClipboardEntry) {
        if (isPassword) return
        clearPrediction(clearChain = true)
        commitText(entry.text)
    }

    override fun onClipboardTogglePin(entry: ClipboardEntry) {
        if (isPassword) return
        submitSafe(userDataExecutor) {
            val next = runCatching { clipboardStore.togglePin(entry.id) }.getOrDefault(clipboardEntries)
            mainHandler.post {
                clipboardEntries = next
                if (panel == Panel.CLIPBOARD && !isPassword) render()
            }
        }
    }

    override fun onClipboardPushToPc(entry: ClipboardEntry) {
        val s = session ?: return
        if (isSensitiveInput || !ImePrefs.clipboardSync(this) || !peerReady()) return
        val cls = fieldClass
        val devName = localDeviceName()
        submitSafe(p2pExecutor) {
            if (isSensitiveInput || !ImePrefs.clipboardSync(this)) return@submitSafe
            val ok = runCatching { s.pushClipboardTextToPeer(cls, devName, entry.text) }.getOrDefault(false)
            drainHubUnauthorizedIfNeeded(s)
            mainHandler.post {
                root?.topBar?.flashStatus(if (ok) "已推送到电脑剪贴板" else "电脑未连接或未开启剪贴板同步")
            }
        }
    }

    override fun onClipboardCopyLocal(entry: ClipboardEntry) {
        // Record 2-second anti-loop guard before writing Android system clipboard.
        lastLocalCopyGuardSha = entry.sha384Hex
        lastLocalCopyGuardAt = SystemClock.elapsedRealtime()
        copyToClipboard(entry.text)
    }

    override fun onClipboardDelete(entry: ClipboardEntry) {
        if (isPassword) return
        submitSafe(userDataExecutor) {
            val next = runCatching { clipboardStore.delete(entry.id) }.getOrDefault(clipboardEntries)
            mainHandler.post {
                clipboardEntries = next
                if (panel == Panel.CLIPBOARD && !isPassword) render()
            }
        }
    }

    override fun onClipboardClearUnpinned() {
        if (isPassword) return
        submitSafe(userDataExecutor) {
            val next = runCatching { clipboardStore.clearUnpinned() }.getOrDefault(emptyList())
            mainHandler.post {
                clipboardEntries = next
                if (panel == Panel.CLIPBOARD && !isPassword) render()
            }
        }
    }

    override fun onClipboardPasteSystem() {
        if (isPassword) return
        clearPrediction(clearChain = true)
        currentInputConnection?.performContextMenuAction(android.R.id.paste)
    }

    override fun onClipboardBack() {
        showPanel(if (numberField) Panel.NUMPAD else Panel.LETTERS)
    }

    override fun onClipboardBackspace() = onBackspace()

    override fun canPushClipboardToPc(): Boolean =
        !isSensitiveInput && ImePrefs.clipboardSync(this) && peerReady()

    override fun onExpandCandidates() {
        if (!hasComposition()) return
        ensureLatestDecodedSync()
        val pending = pendingRemoteCandidates
        pendingRemoteCandidates = null
        if (pending != null && pending.first == epoch && pending.second == generation) {
            candidates = pending.third
        }
        expanded = true
        expandedSingleCharTab = false
        expandedSingleCharPinyin = null
        if (isT9Active) {
            val pills = currentT9PillSlots()
            val carried = (collapsedRailTarget as? CollapsedRailTarget.SlotInterval)?.let { it.startDigit to it.endDigit }
            val chosen = if (carried != null && pills.any { it.startDigit == carried.first && it.endDigit == carried.second }) {
                carried
            } else {
                T9ConstraintController.selectDefaultFocusSlot(pills)?.let { it.startDigit to it.endDigit }
            }
            expandedFocusSlot = chosen
            if (chosen != null) {
                querySlotOptionsAsync(chosen.first, chosen.second)
            }
        }
        render()
    }

    override fun onCollapseCandidates() {
        val pending = pendingRemoteCandidates
        pendingRemoteCandidates = null
        if (pending != null && pending.first == epoch && pending.second == generation && hasComposition()) {
            candidates = pending.third
        }
        expanded = false
        expandedSingleCharTab = false
        expandedSingleCharPinyin = null
        render(resetCandidateScroll = false)
    }

    override fun onCandidateStripInteractionEnded() {
        val pending = pendingRemoteCandidates ?: return
        if (expanded || !hasComposition() || root?.topBar?.isCandidateStripInteracting == true) return
        pendingRemoteCandidates = null
        if (pending.first != epoch || pending.second != generation) return
        candidates = pending.third
        renderTopBar(resetCandidateScroll = false)
    }

    override fun onPanelInteractionEnded() {
        val pending = pendingRemoteCandidates ?: return
        if (!expanded || !hasComposition() || root?.panel?.isInteracting == true) return
        pendingRemoteCandidates = null
        if (pending.first != epoch || pending.second != generation) return
        candidates = pending.third
        if (isT9Active) {
            root?.panel?.setT9ExpandedState(buildExpandedT9State(), resetScroll = false)
        } else {
            root?.panel?.setCandidates(candidateItems(includeLowConfidence = true), candidateRuby(), resetScroll = false)
        }
        renderTopBar(resetCandidateScroll = false)
    }

    override fun onToggleRuby() {
        ruby = !ruby
        ImePrefs.setRuby(this, ruby)
        render()
    }

    /** Long press on an expanded candidate: type it, its pinyin or its zhuyin, or copy the pinyin. */
    override fun candidateMenu(index: Int): PopupOverlay.Menu? {
        val c = candidates.getOrNull(index) ?: return null
        if (c.extra) return null
        val syllables = PinyinTones.pinyin(this, c.text, syllablesFor(c)) ?: return null
        val pinyin = syllables.joinToString(" ")
        val zhuyin = syllables.joinToString(" ") { PinyinTones.zhuyin(it) }
        return PopupOverlay.Menu(
            null,
            listOf(
                PopupOverlay.MenuItem("上屏", c.text),
                PopupOverlay.MenuItem("上屏", pinyin),
                PopupOverlay.MenuItem("上屏", zhuyin),
                PopupOverlay.MenuItem("复制", pinyin),
            ),
        )
    }

    override fun onCandidateMenuPicked(index: Int, item: Int) {
        val c = candidates.getOrNull(index) ?: return
        val menu = candidateMenu(index) ?: return
        when (item) {
            0 -> pickCandidate(index)
            1, 2 -> {
                // The pinyin or zhuyin replaces the word but consumes the same letters.
                applyPick(c.copy(text = menu.items[item].text), learn = false)
                expanded = false
                render()
            }
            3 -> copyToClipboard(menu.items[3].text)
        }
    }

    override fun onToolbarAction(action: TopBar.ToolbarAction) {
        when (action) {
            TopBar.ToolbarAction.CLIPBOARD -> openClipboardPanel()
            TopBar.ToolbarAction.EDIT -> showPanel(Panel.EDIT)
            TopBar.ToolbarAction.SCRIPT -> {
                traditionalOutput = !traditionalOutput
                ImePrefs.setTraditionalOutput(this, traditionalOutput)
                session?.setTraditionalOutput(traditionalOutput)
                if (hasComposition() && !emojiSearch) updateComposition() else renderTopBar()
                root?.topBar?.flashStatus(if (traditionalOutput) "输出 · 繁体中文" else "输出 · 简体中文")
            }
            TopBar.ToolbarAction.LAYOUT -> {
                if (hasComposition()) commitAllComposition()
                val nextMode = if (zhT9) ImePrefs.ZH_LAYOUT_QWERTY else ImePrefs.ZH_LAYOUT_T9
                zhT9 = nextMode == ImePrefs.ZH_LAYOUT_T9
                ImePrefs.setZhLayout(this, nextMode)
                render()
                root?.topBar?.flashStatus(if (zhT9) "键盘 · 九宫格拼音" else "键盘 · 26 键全拼")
            }
            TopBar.ToolbarAction.PUNCT -> {
                halfPunct = !halfPunct
                ImePrefs.setHalfPunct(this, halfPunct)
                render()
                root?.topBar?.flashStatus(if (halfPunct) "英文标点 · 半角" else "中文标点 · 全角")
            }
            TopBar.ToolbarAction.SKIN -> {
                val next = (ImePrefs.skin(this) + 1) % Skins.NAMES.size
                ImePrefs.setSkin(this, next)
                applyTheme()
                render()
                root?.topBar?.flashStatus("皮肤 · ${Skins.NAMES[next]}")
            }
            TopBar.ToolbarAction.SETTINGS -> {
                runCatching {
                    startActivity(Intent(this, SettingsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }
                requestHideSelf(0)
            }
            TopBar.ToolbarAction.HIDE -> requestHideSelf(0)
        }
    }

    override fun onResetComposition() {
        clearComposition()
        expanded = false
        render()
    }

    override fun onPanelBackspace() = onBackspace()

    // ------------------------------------------------------------------ misc

    private fun runStartupBenchmark(): DevicePerformanceReport {
        val am = getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
        val memInfo = ActivityManager.MemoryInfo()
        am.getMemoryInfo(memInfo)
        val totalRamMb = (memInfo.totalMem / (1024L * 1024L)).toULong()
        return evaluateDevicePerformance(totalRamMb, am.isLowRamDevice)
    }

    companion object {
        private const val TAG = "CnimeIme"
        private const val ASSET_LEXICON = "lexicon/system.lexicon"
        private const val ASSET_LM = "lexicon/lattice-lm.bin"
        private const val USER_LUA_FILE = "user_rules.lua"
        private const val SLEEP_TIMEOUT_MS = 30_000L
        private const val USER_DATA_FLUSH_DELAY_MS = 5_000L
        private const val USER_DATA_SYNC_FLUSH_TIMEOUT_MS = 2_500L
        private const val CRDT_AUTO_SYNC_INTERVAL_MS = 120_000L
        private const val MDNS_COOLDOWN_MS = 15_000L
        private const val BEACON_THROTTLE_MS = 20_000L
        private const val CLIPBOARD_POLL_INTERVAL_MS = 1_500L
        private const val CLIPBOARD_PILL_TTL_MS = 15_000L
        private const val LOCAL_COPY_ANTI_LOOP_MS = 2_000L
        private const val EXTRA_IS_SENSITIVE_KEY = "android.content.extra.IS_SENSITIVE"
        private const val LEFT_CONTEXT_CHARS = 32
        private const val REMOTE_TIMEOUT_MS = 120u
        private const val SLOW_LINK_WARN_MS = 60L
        private const val LATENCY_SAMPLES = 7
        private const val DOUBLE_TAP_MS = 350L
        /** Emoji and symbols for the pinyin come after this many words. */
        private const val EXTRAS_AT = 2
        private const val MAX_SEARCH_RESULTS = 48
        private val ASCII_VARIATIONS = setOf(
            InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
            InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS,
            InputType.TYPE_TEXT_VARIATION_URI,
        )

        @Volatile
        private var activeServiceRef: WeakReference<CnimeInputMethodService>? = null

        private val hubRevocationCoordinator = HubRevocationRetryCoordinator()

        fun peekPendingLuaFromActiveService(): PendingLuaProposalFfi? =
            activeServiceRef?.get()?.session?.peekPendingLuaProposal()

        /**
         * Drains any pending Hub HTTP 401 revocation from [session] and atomically unlinks the
         * revoked token inside [KeystoreCredentialsStore.updateLocked] only if its SHA-384 still
         * matches (preventing lost updates against concurrent pairing or Hub re-linking).
         * Transient Keystore/fsync errors retain the digest in [hubRevocationCoordinator] for retry.
         */
        fun persistHubUnauthorizedIfNeeded(
            context: Context,
            store: KeystoreCredentialsStore,
            session: MobileImeSession,
        ): Boolean {
            val appContext = context.applicationContext
            val unlinked = hubRevocationCoordinator.drainAndPersist(
                takePendingTokenSha384 = {
                    runCatching { session.takeHubUnauthorizedTokenSha384() }.getOrNull()
                },
                applyAtomicUnlink = { revokedTokenSha ->
                    store.updateLocked { current, save ->
                        if (current == null) return@updateLocked false
                        val updated = unlinkHubAccountIfTokenSha384Matches(current, revokedTokenSha)
                            ?: return@updateLocked false
                        try {
                            val hasRemainingPeers = runCatching { listTrustedPeers(updated).isNotEmpty() }.getOrDefault(false)
                            save(updated)
                            if (!hasRemainingPeers) {
                                runCatching { File(appContext.filesDir, "p2p_peer_addr.txt").delete() }
                            }
                            true
                        } finally {
                            updated.fill(0)
                        }
                    }
                },
                onFailure = { err ->
                    Log.w(TAG, "persist hub-revoked credentials failed; will retry", err)
                },
            )
            if (!unlinked) return false
            ImePrefs.activePeerSnapshot = runCatching { session.activePeerInfo() }.getOrNull()
            ImePrefs.bumpP2pReloadSeq(appContext)
            return true
        }

        /**
         * Drains any refreshed Passport / signed `PeerDirectory` / signed `RelayMap` /
         * ML-DSA-87-authenticated LAN address cache delta emitted by [session] and merges it
         * atomically inside [KeystoreCredentialsStore.updateLocked] (zeroizing temporary buffers).
         */
        fun persistHubCredentialsUpdateIfNeeded(
            store: KeystoreCredentialsStore,
            session: MobileImeSession,
        ): Boolean {
            val updateJson = runCatching { session.takeHubCredentialsUpdateJson() }.getOrNull()
                ?: return false
            return try {
                runCatching {
                    store.updateLocked { current, save ->
                        if (current == null) return@updateLocked false
                        val merged = mergeHubCredentialsUpdate(current, updateJson)
                            ?: return@updateLocked false
                        try {
                            save(merged)
                            true
                        } finally {
                            merged.fill(0)
                        }
                    }
                }.onFailure { err ->
                    Log.w(TAG, "persist refreshed hub credentials update failed", err)
                }.getOrDefault(false)
            } finally {
                updateJson.fill(0)
            }
        }

        /**
         * Drains any pending Hub HTTP 401 revocation from the active IME session and persists the
         * unlinked credentials (guarded by token SHA-384 match) on the caller's background thread.
         */
        fun drainHubUnauthorizedOnActiveService(context: Context): Boolean {
            val svc = activeServiceRef?.get() ?: return false
            val s = svc.session ?: return false
            return svc.drainHubUnauthorizedIfNeeded(s, context.applicationContext)
        }

        /**
         * Atomically verifies [expectedSha384Hex] and activates the pending Lua script inside Rust
         * under both `pending_lua` and `lua` locks, then atomically persists `user_rules.lua`.
         * Must be invoked from a background thread (never on the UI thread).
         */
        fun respondPendingLuaOnActiveService(
            context: Context,
            accept: Boolean,
            expectedSha384Hex: String,
        ): Result<String?> {
            val svc = activeServiceRef?.get()
                ?: return Result.failure(IllegalStateException("输入法服务未运行"))
            val s = svc.session
                ?: return Result.failure(IllegalStateException("输入法引擎未初始化"))
            return runCatching {
                val committed = s.respondPendingLuaProposal(accept, expectedSha384Hex)
                    ?: return@runCatching null
                if (!accept) {
                    return@runCatching committed
                }
                val appFiles = context.applicationContext.filesDir
                val target = File(appFiles, USER_LUA_FILE)
                val tmp = File(appFiles, "$USER_LUA_FILE.${UUID.randomUUID()}.tmp")
                try {
                    FileOutputStream(tmp).use { fos ->
                        fos.write(committed.toByteArray(StandardCharsets.UTF_8))
                        fos.fd.sync()
                    }
                    if (!tmp.renameTo(target)) {
                        throw java.io.IOException("无法原子写入 Lua 规则文件")
                    }
                } catch (t: Throwable) {
                    tmp.delete()
                    throw t
                }
                committed
            }
        }

        fun clearUserDataOnActiveService(): Result<Unit>? {
            val svc = activeServiceRef?.get() ?: return null
            val s = svc.session ?: return null
            if (svc.userDataExecutor.isShutdown) return null
            return runCatching {
                svc.mainHandler.removeCallbacks(svc.flushUserDataRunnable)
                svc.userDataExecutor.submit<Unit> {
                    s.clearUserData()
                    runCatching { s.takeIncomingClipboardItems() }
                    val snap = s.exportUserDataSnapshot()
                    svc.userDataStore.save(snap.bytes)
                    s.markUserDataSaved(snap.seq)
                    runCatching { File(svc.filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).delete() }
                    svc.clipboardStore.clearAll()
                }.get()
                svc.mainHandler.post {
                    svc.clipboardEntries = emptyList()
                    svc.dismissClipboardPill()
                    if (svc.panel == Panel.CLIPBOARD && !svc.isPassword) svc.render()
                    if (svc.hasComposition() && !svc.emojiSearch) svc.updateComposition()
                }
            }
        }

        /**
         * Triggers an immediate force reconnect from the Collab settings screen when the IME
         * service is running and not in sensitive or local-only mode.
         */
        fun triggerForceReconnectOnActiveService(): Boolean {
            val svc = activeServiceRef?.get() ?: return false
            if (svc.isSensitiveInput ||
                !svc.sensitiveP2pLifecycle.shouldAllowForceReconnect(svc.runMode == RunMode.LOCAL_ONLY)
            ) {
                return false
            }
            svc.mainHandler.post {
                if (svc.isSensitiveInput ||
                    !svc.sensitiveP2pLifecycle.shouldAllowForceReconnect(svc.runMode == RunMode.LOCAL_ONLY)
                ) {
                    return@post
                }
                svc.resetMdnsCooldown()
                svc.peerLinkStateCoordinator.requestWakeup(force = true)
            }
            return true
        }

        fun syncUserDataNowOnActiveService(): Result<Boolean>? {
            val svc = activeServiceRef?.get() ?: return null
            val s = svc.session ?: return null
            if (svc.isSensitiveInput || svc.sensitiveP2pLifecycle.isScreenOff) {
                return Result.failure(IllegalStateException("密码、无痕或息屏状态下禁止网络同步"))
            }
            if (svc.runMode == RunMode.LOCAL_ONLY) {
                return Result.failure(IllegalStateException("当前处于仅本机离线模式"))
            }
            val syncNetGen = svc.networkGen
            return runCatching {
                val changed = CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
                    hasDirty = { s.hasDirtyUserData() },
                    exportSnapshot = {
                        val snap = s.exportUserDataSnapshot()
                        snap.seq to snap.bytes
                    },
                    saveEncryptedSnapshot = { bytes ->
                        svc.saveUserDataOnExecutorSync(bytes)
                    },
                    markSaved = { seq ->
                        s.markUserDataSaved(seq)
                    },
                    runSync = {
                        try {
                            s.syncUserDataNow()
                        } finally {
                            svc.drainHubUnauthorizedIfNeeded(s)
                        }
                    },
                    didSyncChange = { it },
                )
                if (!svc.isSensitiveInput) {
                    runCatching { s.activePeerInfo() }.getOrNull()?.let { info ->
                        ImePrefs.activePeerSnapshot = info
                        svc.mainHandler.post {
                            svc.syncActivePeerChannelIfPromoted(s, info, syncNetGen)
                        }
                    }
                }
                changed
            }
        }
    }
}
