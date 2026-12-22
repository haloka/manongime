package link.socie.ime

import android.app.ActivityManager
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.res.Configuration
import android.inputmethodservice.InputMethodService
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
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
import java.util.concurrent.atomic.AtomicLong
import link.socie.ime.p2p.MdnsPeerDiscovery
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
import uniffi.ime_ffi.ClipboardSyncItemFfi
import uniffi.ime_ffi.DevicePerformanceReport
import uniffi.ime_ffi.FusedCandidateList
import uniffi.ime_ffi.InputFieldClass
import uniffi.ime_ffi.MobileImeSession
import uniffi.ime_ffi.PendingLuaProposalFfi
import uniffi.ime_ffi.RunMode
import uniffi.ime_ffi.convertScriptToSimplified
import uniffi.ime_ffi.evaluateDevicePerformance
import uniffi.ime_ffi.isHubAccountLinked
import uniffi.ime_ffi.listTrustedPeers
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
    )
    private data class LocalMeta(val pinyin: String, val consumed: Int)
    private data class DecodeOutput(
        val epoch: ULong,
        val generation: ULong,
        val left: String,
        val isT9: Boolean,
        val normalizedPinyin: String,
        val t9PinyinDisplay: String,
        val t9Sidebar: List<String>,
        val t9SidebarConsumed: List<Int>,
        val customMatches: List<CustomPhrase>,
        val extras: List<Cand>,
        val candidates: List<Cand>,
        val localMeta: Map<String, LocalMeta>,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private val decodeExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val p2pExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val lexiconLoader: ExecutorService = Executors.newSingleThreadExecutor()
    private val userDataExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val decodeInputSeq = AtomicLong(0)
    private val decodeDoneSeq = AtomicLong(0)
    private val latestGeneration = AtomicLong(0)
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
                customPhrases = ImePrefs.customPhrases(this)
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
                        } else {
                            // Never delete the file raw — preserve bumped clear_epoch so peers don't resurrect old terms.
                            val existing = userDataStore.load()
                            val tmp = MobileImeSession(RunMode.LOCAL_ONLY)
                            try {
                                if (existing != null) tmp.loadUserDataBytes(existing)
                                tmp.clearUserData()
                                tmp.setLearningEnabled(learningOn)
                                userDataStore.save(tmp.exportUserDataSnapshot().bytes)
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
                    cancelActiveMdns()
                    val s = session
                    if (s != null) submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
                } else {
                    // Bump epoch so switching LOCAL_ONLY -> collaborative within the same editor
                    // advances past mdnsCancelledEpoch and allows fresh mDNS discovery.
                    bumpEpoch()
                    resetMdnsCooldown()
                    if (!isSensitiveInput) triggerLazyPeerWakeup()
                }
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
    private var inputViewVisible: Boolean = false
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
    private var lastAutoCrdtSyncElapsed = 0L
    private var connectivityCallback: ConnectivityManager.NetworkCallback? = null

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
    @Volatile private var customPhrases: List<CustomPhrase> = emptyList()
    private val undoCommitBuffer = UndoCommitBuffer()
    private var lastEnglishSpaceAtElapsed = 0L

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
    private var t9Sidebar: List<String> = emptyList()
    private var t9SidebarConsumed: List<Int> = emptyList()
    private var t9PinyinDisplay = ""
    private var zhT9 = false
    private val partialText = StringBuilder()
    private val partialPinyins = ArrayList<String>()
    private var normalizedPinyin = ""
    private var candidates: List<Cand> = emptyList()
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
    private var generation: ULong = 0uL
    private val latencies = ArrayDeque<Long>()
    private var link = TopBar.LinkStatus("本机", TopBar.Tone.OFF)

    private val flushUserDataRunnable = Runnable {
        flushUserDataAsync()
    }

    private val sleepRunnable = Runnable {
        // Keyboard hidden for 30 s: release P2P sockets and timers so idle battery draw stays 0.
        cancelActiveMdns()
        val s = session ?: return@Runnable
        submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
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

    private fun cutoffP2pAndClipboardForSensitive(curEpoch: ULong) {
        mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
        dismissClipboardPill()
        cancelActiveMdns(curEpoch)
        updateActivePeer(null)
        val s = session
        if (s != null) submitSafe(p2pExecutor) { runCatching { s.sleepP2p() } }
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
        customPhrases = ImePrefs.customPhrases(this)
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
                mainHandler.post {
                    refreshLink()
                    renderTopBar()
                }
            }
            registerNetworkChangeCallback()
        }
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
            val hasHubOrPeers = credentials != null && (
                addr.isNotEmpty() ||
                    isHubAccountLinked(credentials) ||
                    runCatching { listTrustedPeers(credentials).isNotEmpty() }.getOrDefault(false)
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
                val s = session ?: return
                submitSafe(p2pExecutor) { runCatching { s.notifyNetworkChanged() } }
            }

            override fun onLost(network: Network) {
                val s = session ?: return
                submitSafe(p2pExecutor) { runCatching { s.notifyNetworkChanged() } }
            }
        }
        if (runCatching { cm.registerDefaultNetworkCallback(cb) }.isSuccess) {
            connectivityCallback = cb
        }
    }

    private fun reloadP2pConfiguration() {
        val s = session ?: return
        submitSafe(p2pExecutor) {
            applyP2pCredentialsFromDisk(s)
            mainHandler.post {
                refreshLink()
                renderTopBar()
                if (!isSensitiveInput) triggerLazyPeerWakeup()
            }
        }
    }

    override fun onDestroy() {
        if (activeServiceRef?.get() === this) activeServiceRef = null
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
        ImePrefs.unregisterListener(this, prefsListener)
        mainHandler.removeCallbacksAndMessages(null)
        flushUserDataAsync()
        userDataExecutor.shutdown()
        runCatching { userDataExecutor.awaitTermination(500, TimeUnit.MILLISECONDS) }
        decodeExecutor.shutdownNow()
        p2pExecutor.shutdownNow()
        lexiconLoader.shutdownNow()
        runCatching { decodeExecutor.awaitTermination(200, TimeUnit.MILLISECONDS) }
        runCatching { p2pExecutor.awaitTermination(200, TimeUnit.MILLISECONDS) }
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
        val curEpoch = bumpEpoch()
        privacyGuard.onInputStarted(attribute, SystemClock.elapsedRealtime())
        syncWindowSecureFlag()
        if (isSensitiveInput) {
            cutoffP2pAndClipboardForSensitive(curEpoch)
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
        val curEpoch = bumpEpoch()
        privacyGuard.onInputStarted(info, SystemClock.elapsedRealtime())
        inlineComposing.reset()
        clearComposition(clearInline = false)
        clearPrediction(clearChain = true)
        undoCommitBuffer.clear()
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
        refreshLink()
        refreshAutoCaps()
        render()
        // The keyboard's slide-in (~150-300 ms) is the lazy wake-up window for QUIC 0/1-RTT probing.
        // ADR-01 / P0-2: entering a Password or Incognito field cancels mDNS discovery and cuts active P2P sockets at once.
        if (isSensitiveInput) {
            cutoffP2pAndClipboardForSensitive(curEpoch)
        } else {
            triggerLazyPeerWakeup()
            if (ImePrefs.clipboardSync(this)) scheduleClipboardPoll()
        }
    }

    override fun onFinishInputView(finishingInput: Boolean) {
        super.onFinishInputView(finishingInput)
        val wasSensitive = isSensitiveInput
        inputViewVisible = false
        // NEVER reset fieldClass or noPersonalizedLearning here; sticky sensitivity remains active
        // until onStartInput / onStartInputView explicitly binds a non-password, non-incognito editor.
        privacyGuard.onFinishInputView(finishingInput)
        mainHandler.removeCallbacks(pollIncomingClipboardRunnable)
        dismissClipboardPill()
        if (inlineComposing.active) {
            runCatching { currentInputConnection?.finishComposingText() }
            inlineComposing.reset()
        }
        clearComposition(clearInline = false)
        clearPrediction(clearChain = true)
        undoCommitBuffer.clear()
        lastEnglishSpaceAtElapsed = 0L
        expanded = false
        root?.cancelAllTouches()
        mainHandler.removeCallbacks(flushUserDataRunnable)
        flushUserDataAsync()
        val s = session
        if (!wasSensitive && runMode != RunMode.LOCAL_ONLY && s != null && s.hasConfiguredPeer()) {
            val now = SystemClock.elapsedRealtime()
            if (now - lastAutoCrdtSyncElapsed >= CRDT_AUTO_SYNC_INTERVAL_MS && !p2pExecutor.isShutdown) {
                lastAutoCrdtSyncElapsed = now
                submitSafe(p2pExecutor) {
                    if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
                    val synced = runCatching { s.syncUserDataNow() }.getOrDefault(false)
                    drainHubUnauthorizedIfNeeded(s)
                    if (synced) {
                        flushUserDataAsync()
                    }
                }
            }
        }
        mainHandler.removeCallbacks(sleepRunnable)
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
            undoCommitBuffer.clear()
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

    private fun render() {
        syncWindowSecureFlag()
        val r = root ?: return
        if (panel == Panel.CLIPBOARD && !isPassword) {
            expanded = false
            r.showClipboardPanel(clipboardEntries)
        } else if (expanded && hasComposition()) {
            r.showPanel(candidateItems(), candidateRuby())
        } else {
            expanded = false
            r.showKeys(currentLayout())
        }
        renderTopBar()
    }

    private fun currentLayout(): KeyboardLayout {
        val enter = if (hasComposition()) EnterSpec("确定", null, accent = false) else baseEnter
        return when (panel) {
            Panel.NUMPAD -> Layouts.numberPad(enter)
            Panel.NUMBERS -> Layouts.numbers(enter)
            Panel.SYMBOLS -> symbolLayout()
            Panel.EDIT -> Layouts.edit(editSelecting, enter)
            Panel.CLIPBOARD -> Layouts.chinese(enter, halfPunct)
            Panel.LETTERS -> when {
                isPassword -> Layouts.password(shift, enter)
                isT9Active -> Layouts.chineseT9(enter, halfPunct, hasComposition(), t9Sidebar, t9SidebarConsumed)
                lang == Lang.ZH || emojiSearch -> Layouts.chinese(enter, halfPunct)
                else -> Layouts.english(shift, enter, SymbolData.ACCENTS)
            }
        }
    }

    private fun renderTopBar() {
        val bar = root?.topBar ?: return
        when {
            isPassword -> bar.showPrivacy()
            panel == Panel.SYMBOLS -> renderSymbolBar(bar)
            emojiSearch && expanded && hasComposition() -> bar.showExpandedHead(pinyinDisplay(), searchStatus(), ruby = false)
            emojiSearch -> bar.showComposing(
                if (!hasComposition()) "打拼音找表情，按「符号」回表情" else pinyinDisplay(),
                candidateItems(),
                searchStatus(),
            )
            hasComposition() && expanded -> bar.showExpandedHead(pinyinDisplay(), link, ruby)
            hasComposition() -> bar.showComposing(pinyinDisplay(), candidateItems(), link)
            clipboardPillEntry != null && panel != Panel.CLIPBOARD ->
                bar.showClipboardPill(formatClipboardPill(clipboardPillEntry!!))
            predictionCandidates.isNotEmpty() && panel == Panel.LETTERS && lang == Lang.ZH ->
                bar.showPredictions(predictionCandidates)
            else -> bar.showToolbar(
                link,
                halfPunct,
                if (panel == Panel.LETTERS && lang == Lang.ZH) zhT9 else null,
                traditionalOutput,
                when (panel) {
                    Panel.CLIPBOARD -> TopBar.ToolbarAction.CLIPBOARD
                    Panel.EDIT -> TopBar.ToolbarAction.EDIT
                    else -> null
                },
            )
        }
    }

    private fun candidateItems() = candidates.map {
        TopBar.Candidate(it.text, it.fromPc, emoji = it.extra && !it.custom && EmojiData.itemOf(it.text) != null)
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

    /** The pinyin as the engine split it (`ta'zai'shi`), or as typed when the split does not cover it all. */
    private fun pinyinDisplay(): String {
        if (isT9Active || t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()) {
            if (t9PinyinDisplay.isNotEmpty()) return t9PinyinDisplay
            return rawT9Fallback()
        }
        val raw = composing.toString()
        val letters = raw.count { it != '\'' }
        val norm = normalizedPinyin.trim()
        if (norm.isNotEmpty() && norm.count { it != ' ' } == letters) return norm.replace(' ', '\'')
        return raw
    }

    private fun rawT9Fallback(): String {
        val digitsStr = t9Digits.toString()
        if (t9LockedSyllables.isEmpty()) return digitsStr
        val head = t9LockedSyllables.joinToString("'")
        return if (digitsStr.isEmpty()) "$head'" else "$head'$digitsStr"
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
        t9Sidebar = emptyList()
        t9SidebarConsumed = emptyList()
        t9PinyinDisplay = ""
        clearPartialComposition()
        candidates = emptyList()
        customMatches = emptyList()
        extras = emptyList()
        localMeta = emptyMap()
        normalizedPinyin = ""
        val seq = decodeInputSeq.incrementAndGet()
        decodeDoneSeq.set(seq)
        generation += 1uL
        latestGeneration.set(generation.toLong())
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

    private fun updateComposition() {
        if (!hasComposition()) {
            clearComposition()
            expanded = false
            render()
            return
        }
        syncInlineComposing()
        scheduleDecode()
        render()
    }

    private fun allocateNextGeneration(curEpoch: ULong, isEmojiSearch: Boolean): ULong {
        val nextGen = if (isEmojiSearch) {
            generation + 1uL
        } else {
            session?.let { engine -> runCatching { engine.nextGeneration(curEpoch) }.getOrNull() }
                ?: (generation + 1uL)
        }
        generation = nextGen
        latestGeneration.set(nextGen.toLong())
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
        val phraseSnapshot = if (isPwd || isEmoji) emptyList() else customPhrases
        val nextGen = allocateNextGeneration(curEpoch, isEmoji)
        val raw26 = composing.toString()
        val lockedCopy = t9LockedSyllables.toList()
        val digitsCopy = t9Digits.toString()
        val left = textBeforeCursor()
        // Preedit updates immediately; invalidate stale T9 display until fresh engine result arrives.
        t9PinyinDisplay = ""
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
                left,
            )
            mainHandler.post { applyDecodeOutput(seq, out) }
        }
    }

    private fun ensureLatestDecodedSync() {
        if (!hasComposition()) return
        if (decodeDoneSeq.get() >= decodeInputSeq.get()) return
        val seq = decodeInputSeq.incrementAndGet()
        val curEpoch = epoch
        val isEmoji = emojiSearch
        val nextGen = allocateNextGeneration(curEpoch, isEmoji)
        val out = computeDecodeOutput(
            curEpoch,
            nextGen,
            isT9Active,
            isEmoji,
            isPassword,
            ImePrefs.pinyinSymbols(this),
            traditionalOutput,
            if (isPassword || isEmoji) emptyList() else customPhrases,
            composing.toString(),
            t9LockedSyllables.toList(),
            t9Digits.toString(),
            textBeforeCursor(),
        )
        applyDecodeOutput(seq, out)
    }

    private fun computeDecodeOutput(
        curEpoch: ULong,
        nextGen: ULong,
        useT9: Boolean,
        isEmojiSearch: Boolean,
        isPwd: Boolean,
        pinyinSymbolsOn: Boolean,
        traditionalOn: Boolean,
        phraseList: List<CustomPhrase>,
        raw26: String,
        lockedCopy: List<String>,
        digitsCopy: String,
        left: String,
    ): DecodeOutput {
        val s = session
        val started = SystemClock.elapsedRealtimeNanos()
        if (useT9) {
            val result = s?.let { engine ->
                runCatching { engine.decodeT9(lockedCopy, digitsCopy, left, 32u) }
                    .onFailure { Log.w(TAG, "t9 decode failed", it) }
                    .getOrNull()
            }
            if (Log.isLoggable(TAG, Log.DEBUG)) {
                val ms = (SystemClock.elapsedRealtimeNanos() - started) / 1_000_000.0
                Log.d(TAG, "t9 decode %.1f ms, %d locked, %d digits, %d candidates".format(ms, lockedCopy.size, digitsCopy.length, result?.candidates?.size ?: 0))
            }
            val normPy = result?.normalizedPinyin.orEmpty()
            val dispPy = result?.pinyinDisplay.orEmpty()
            val decoded = result?.candidates.orEmpty()
                .filter { it.text.isNotEmpty() }
                .map { Cand(it.text, it.pinyin, it.consumedBytes.toInt(), fromPc = false) }
            val fallbackText = lockedCopy.joinToString("") + digitsCopy.replace("'", "")
            val words = decoded.ifEmpty { listOf(Cand(fallbackText, "", 0, fromPc = false)) }
            val pinyinForExtras = normPy.replace(" ", "")
            val matchedCustom = if (!isPwd && pinyinForExtras.isNotEmpty()) {
                CustomPhraseStore.matchExact(phraseList, pinyinForExtras)
            } else {
                emptyList()
            }
            val nextExtras = if (pinyinForExtras.isNotEmpty()) {
                symbolExtras(pinyinForExtras, words, isPwd, pinyinSymbolsOn, traditionalOn)
            } else {
                emptyList()
            }
            val finalCands = mergeCustomAndExtras(words, matchedCustom, nextExtras)
            val meta = words.associate { it.text to LocalMeta(it.pinyin, it.consumed) }
            val sidebar = result?.sidebar.orEmpty().map { it.syllable }
            val sidebarCons = result?.sidebar.orEmpty().map { it.consumedDigits.toInt() }
            return DecodeOutput(
                epoch = curEpoch,
                generation = nextGen,
                left = left,
                isT9 = true,
                normalizedPinyin = normPy,
                t9PinyinDisplay = dispPy,
                t9Sidebar = sidebar,
                t9SidebarConsumed = sidebarCons,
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
            .map { Cand(it.text, it.pinyin, it.consumedBytes.toInt(), fromPc = false) }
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
                t9Sidebar = emptyList(),
                t9SidebarConsumed = emptyList(),
                customMatches = emptyList(),
                extras = emptyList(),
                candidates = searched,
                localMeta = emptyMap(),
            )
        }
        val matchedCustom = if (!isPwd) CustomPhraseStore.matchExact(phraseList, raw26) else emptyList()
        val nextExtras = symbolExtras(raw26, words, isPwd, pinyinSymbolsOn, traditionalOn)
        val finalCands = mergeCustomAndExtras(words, matchedCustom, nextExtras)
        val meta = words.associate { it.text to LocalMeta(it.pinyin, it.consumed) }
        return DecodeOutput(
            epoch = curEpoch,
            generation = nextGen,
            left = left,
            isT9 = false,
            normalizedPinyin = normPy,
            t9PinyinDisplay = "",
            t9Sidebar = emptyList(),
            t9SidebarConsumed = emptyList(),
            customMatches = matchedCustom,
            extras = nextExtras,
            candidates = finalCands,
            localMeta = meta,
        )
    }

    private fun applyDecodeOutput(seq: Long, out: DecodeOutput) {
        if (decodeDoneSeq.get() < seq) decodeDoneSeq.set(seq)
        if (seq != decodeInputSeq.get() || out.epoch != epoch || !hasComposition()) return
        normalizedPinyin = out.normalizedPinyin
        if (out.isT9) {
            t9PinyinDisplay = out.t9PinyinDisplay
            t9Sidebar = out.t9Sidebar
            t9SidebarConsumed = out.t9SidebarConsumed
        }
        customMatches = out.customMatches
        extras = out.extras
        candidates = out.candidates
        localMeta = out.localMeta
        syncInlineComposing()
        render()
        if (!emojiSearch) requestRemoteRerank(out.left)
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
    ): List<Cand> {
        if (isPwd || !pinyinSymbolsOn) return emptyList()
        val found = LinkedHashSet<String>()
        SymbolData.PINYIN_SYMBOLS[raw.replace("'", "")]?.let { found += it }
        for (w in words.take(2)) {
            if (w.consumed == 0) {
                val lookup = if (traditionalOn) {
                    runCatching { convertScriptToSimplified(w.text) }.getOrDefault(w.text)
                } else {
                    w.text
                }
                EmojiData.emojiForWord(this, lookup).take(3).forEach { found += it }
            }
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
        val usingT9 = t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()
        val leftBefore = if ((learn || triggerPrediction) && !c.extra && !isPassword) textBeforeCursor() else ""
        val assembledWord = if (partialText.isNotEmpty()) partialText.toString() + c.text else c.text
        if (usingT9) {
            val prevLocked = t9LockedSyllables.toList()
            val prevLockedDigits = t9LockedDigits.toList()
            val prevDigits = t9Digits.toString()
            val lCount = t9LockedSyllables.size
            val engineDigits = t9Digits.toString().trimEnd('\'')
            val totalUnits = lCount + engineDigits.length
            val isPartialBefore = c.consumed in 1 until totalUnits
            val effectivePinyin = c.pinyin.ifEmpty { if (!isPartialBefore) normalizedPinyin else "" }
            val rawBefore = effectivePinyin.replace(" ", "'").ifEmpty { pinyinDisplay() }
            val topSameSpan = if (learn && !c.extra && !isPassword) {
                candidates.firstOrNull { !it.extra && it.consumed == c.consumed }?.text?.takeIf { it != c.text }
            } else {
                null
            }

            val willFinish = c.consumed <= 0 || c.consumed >= totalUnits
            val canRecordUndo = willFinish && (!c.extra || c.custom) && !isPassword && ImePrefs.undoCommit(this)
            if ((triggerPrediction || canRecordUndo) && (!c.extra || c.custom) && !isPassword) {
                ownCommitPendingCount += 1
                lastCommitTextLen = c.text.length
                lastCommitAtElapsed = SystemClock.elapsedRealtime()
            }
            commitText(c.text)
            if (canRecordUndo) {
                undoCommitBuffer.record(
                    UndoCommitSnapshot(
                        committedText = c.text,
                        restoreT9LockedSyllables = prevLocked,
                        restoreT9LockedDigits = prevLockedDigits,
                        restoreT9Digits = prevDigits,
                    ),
                )
            } else {
                undoCommitBuffer.clear()
            }
            if (c.consumed <= 0 || c.consumed >= totalUnits) {
                t9LockedSyllables.clear()
                t9LockedDigits.clear()
                t9Digits.clear()
            } else if (c.consumed <= lCount) {
                repeat(c.consumed) {
                    if (t9LockedSyllables.isNotEmpty()) t9LockedSyllables.removeAt(0)
                    if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(0)
                }
            } else {
                val digitDrop = (c.consumed - lCount).coerceAtMost(t9Digits.length)
                t9LockedSyllables.clear()
                t9LockedDigits.clear()
                t9Digits.delete(0, digitDrop)
                while (t9Digits.isNotEmpty() && t9Digits[0] == '\'') t9Digits.deleteCharAt(0)
            }
            t9JustLocked = false
            t9PinyinDisplay = ""
            t9Sidebar = emptyList()
            t9SidebarConsumed = emptyList()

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
        val canRecordUndo26 = willFinish26 && (!c.extra || c.custom) && !isPassword && ImePrefs.undoCommit(this)
        if ((triggerPrediction || canRecordUndo26) && (!c.extra || c.custom) && !isPassword) {
            ownCommitPendingCount += 1
            lastCommitTextLen = c.text.length
            lastCommitAtElapsed = SystemClock.elapsedRealtime()
        }
        commitText(c.text)
        if (canRecordUndo26) {
            undoCommitBuffer.record(
                UndoCommitSnapshot(
                    committedText = c.text,
                    restoreComposing26 = rawBefore,
                ),
            )
        } else {
            undoCommitBuffer.clear()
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
        if (!emojiSearch) ensureLatestDecodedSync()
        val c = candidates.getOrNull(index) ?: return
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
        render()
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
        val predGen = allocateNextGeneration(curEpoch, isEmojiSearch = false)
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
                if (predictionCandidates.size >= 2 && peerReady()) {
                    val localTexts = predictionCandidates.map { it.text }
                    submitSafe(p2pExecutor) {
                        if (curEpoch != epoch || latestGeneration.get() != predGen.toLong() ||
                            isSensitiveInput || runMode == RunMode.LOCAL_ONLY
                        ) {
                            return@submitSafe
                        }
                        val fused = runCatching {
                            s.requestRemoteNextWordRerank(cls, curEpoch, predGen, leftCopy, prev1Copy, localTexts, REMOTE_TIMEOUT_MS)
                        }.getOrNull()
                        drainHubUnauthorizedIfNeeded(s)
                        if (fused != null && fused.usedRemote) {
                            mainHandler.post {
                                if (curEpoch != epoch || predGen != predictionGeneration || hasComposition() ||
                                    isSensitiveInput || lang != Lang.ZH || panel != Panel.LETTERS
                                ) {
                                    return@post
                                }
                                predictionCandidates = fused.candidates.map { TopBar.Candidate(it.text, fromPc = it.fromRemote) }
                                renderTopBar()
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
            ensureLatestDecodedSync()
            if (candidates.isEmpty()) {
                val seq = decodeInputSeq.incrementAndGet()
                val curEpoch = epoch
                val nextGen = allocateNextGeneration(curEpoch, isEmojiSearch = false)
                val out = computeDecodeOutput(
                    curEpoch,
                    nextGen,
                    isT9Active,
                    false,
                    isPassword,
                    ImePrefs.pinyinSymbols(this),
                    traditionalOutput,
                    if (isPassword) emptyList() else customPhrases,
                    composing.toString(),
                    t9LockedSyllables.toList(),
                    t9Digits.toString(),
                    textBeforeCursor(),
                )
                applyDecodeOutput(seq, out)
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

    private var activePeer: uniffi.ime_ffi.ActivePeerInfoFfi? = null

    private fun peerReady(): Boolean {
        val s = session ?: return false
        return !isSensitiveInput && runMode != RunMode.LOCAL_ONLY && runCatching { s.hasConfiguredPeer() }.getOrDefault(false)
    }

    private fun medianLatency(): Long = latencies.sorted()[latencies.size / 2]

    private fun shortPeerName(name: String): String {
        val trimmed = name.trim()
        if (trimmed.isEmpty()) return "PC"
        return if (trimmed.length <= 10) trimmed else trimmed.take(9) + "…"
    }

    private fun linkLabelPrefix(): String =
        if (runMode == RunMode.PC_GEEK) {
            val name = activePeer?.deviceName
            if (!name.isNullOrBlank()) "⚡${shortPeerName(name)}" else "⚡PC"
        } else {
            "PC 协同"
        }

    private fun updateActivePeer(info: uniffi.ime_ffi.ActivePeerInfoFfi?) {
        activePeer = info
        ImePrefs.activePeerSnapshot = info
    }

    private fun refreshLink() {
        val prefix = linkLabelPrefix()
        val peer = activePeer
        link = when {
            !peerReady() -> TopBar.LinkStatus("本机", TopBar.Tone.OFF)
            latencies.isNotEmpty() -> TopBar.LinkStatus("$prefix · ${medianLatency()} ms", TopBar.Tone.OK)
            peer != null -> TopBar.LinkStatus("$prefix · ${peer.rttMs} ms", TopBar.Tone.OK)
            else -> TopBar.LinkStatus("$prefix · 连接中", TopBar.Tone.OFF)
        }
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
                refreshLink()
                renderTopBar()
            }
        }
        return unlinked
    }

    private fun triggerLazyPeerWakeup() {
        val s = session ?: return
        if (!peerReady()) return
        val e = epoch
        submitSafe(p2pExecutor) {
            if (e != epoch || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
            val connected = runCatching { s.wakeupPeer() }.getOrDefault(false)
            drainHubUnauthorizedIfNeeded(s)
            if (e != epoch || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
            val info = if (connected) runCatching { s.activePeerInfo() }.getOrNull() else null
            if (connected && e == epoch && !isSensitiveInput && ImePrefs.clipboardSync(this)) {
                pullLatestClipboardAsync(s)
            }
            if (!connected && e == epoch && !isSensitiveInput && runMode != RunMode.LOCAL_ONLY) {
                val now = SystemClock.elapsedRealtime()
                val eligibleForMdns = synchronized(mdnsLock) {
                    ClipboardSecurityPolicy.isMdnsEpochAllowed(
                        taskEpoch = e,
                        currentEpoch = epoch,
                        cancelledEpoch = mdnsCancelledEpoch,
                        isSensitive = isSensitiveInput,
                        isLocalOnly = runMode == RunMode.LOCAL_ONLY,
                    ) && now - lastMdnsAttemptElapsed >= MDNS_COOLDOWN_MS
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
                                            if (e != epoch || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
                                            val updatedOk = runCatching {
                                                s.updatePeerAddr(foundAddr)
                                                s.wakeupPeer()
                                            }.getOrDefault(false)
                                            drainHubUnauthorizedIfNeeded(s)
                                            val updatedInfo = if (updatedOk) runCatching { s.activePeerInfo() }.getOrNull() else null
                                            if (updatedOk && e == epoch && !isSensitiveInput && ImePrefs.clipboardSync(this)) {
                                                pullLatestClipboardAsync(s)
                                            }
                                            mainHandler.post {
                                                if (e != epoch || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@post
                                                if (updatedOk) {
                                                    updateActivePeer(updatedInfo)
                                                    val prefix = linkLabelPrefix()
                                                    val rttText = when {
                                                        latencies.isNotEmpty() -> "${medianLatency()} ms"
                                                        updatedInfo != null -> "${updatedInfo.rttMs} ms"
                                                        else -> "已连接"
                                                    }
                                                    link = TopBar.LinkStatus("$prefix · $rttText", TopBar.Tone.OK)
                                                    renderTopBar()
                                                }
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
                if (e != epoch || isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@post
                updateActivePeer(info)
                val prefix = linkLabelPrefix()
                link = if (connected) {
                    val rttText = when {
                        latencies.isNotEmpty() -> "${medianLatency()} ms"
                        info != null -> "${info.rttMs} ms"
                        else -> "已连接"
                    }
                    TopBar.LinkStatus("$prefix · $rttText", TopBar.Tone.OK)
                } else {
                    TopBar.LinkStatus("PC 未连接 · 本机候选", TopBar.Tone.OFF)
                }
                renderTopBar()
            }
        }
    }

    private fun requestRemoteRerank(left: String) {
        val s = session ?: return
        val words = candidates.filter { !it.extra }
        val targetConsumed = words.firstOrNull()?.consumed ?: return
        val sameSpan = words.filter { it.consumed == targetConsumed }
        val tailWords = words.filter { it.consumed != targetConsumed }
        if (!peerReady() || normalizedPinyin.isEmpty() || sameSpan.size < 2) return
        val e = epoch
        val g = generation
        val texts = sameSpan.map { it.text }
        val field = fieldClass
        val pinyin = if (targetConsumed > 0) {
            sameSpan.firstOrNull()?.pinyin?.takeIf { it.isNotEmpty() } ?: normalizedPinyin
        } else {
            normalizedPinyin
        }
        submitSafe(p2pExecutor) {
            // A newer keystroke superseded this one while it waited in the queue.
            if (latestGeneration.get() != g.toLong() || isSensitiveInput) return@submitSafe
            val started = SystemClock.elapsedRealtime()
            val fused = runCatching { s.requestRemoteRerank(field, e, g, pinyin, left, texts, REMOTE_TIMEOUT_MS) }.getOrNull()
            val ms = SystemClock.elapsedRealtime() - started
            drainHubUnauthorizedIfNeeded(s)
            mainHandler.post { onRemoteResult(e, g, fused, ms, targetConsumed, tailWords) }
        }
    }

    private fun onRemoteResult(
        e: ULong,
        g: ULong,
        fused: FusedCandidateList?,
        ms: Long,
        targetConsumed: Int,
        tailWords: List<Cand>,
    ) {
        if (e != epoch || g != generation || !hasComposition() || isSensitiveInput) return
        if (fused != null && fused.usedRemote) {
            latencies.addLast(ms)
            while (latencies.size > LATENCY_SAMPLES) latencies.removeFirst()
            val prefix = linkLabelPrefix()
            link = TopBar.LinkStatus(
                "$prefix · ${medianLatency()} ms",
                if (fused.lockedFirst) TopBar.Tone.WARN else TopBar.Tone.OK,
            )
            val reranked = fused.candidates.map {
                val meta = localMeta[it.text]
                Cand(it.text, meta?.pinyin.orEmpty(), meta?.consumed ?: targetConsumed, it.fromRemote)
            }
            if (expanded) {
                root?.panel?.cancelTouch()
                root?.overlay?.hideAll()
            }
            candidates = mergeCustomAndExtras(reranked + tailWords, customMatches, extras)
        } else {
            link = TopBar.LinkStatus("PC 超时 · 本机候选", TopBar.Tone.OFF)
            val s = session
            if (s != null && peerReady()) {
                submitSafe(p2pExecutor) {
                    if (isSensitiveInput || runMode == RunMode.LOCAL_ONLY) return@submitSafe
                    if (runCatching { s.shouldDriftReelect() }.getOrDefault(false)) {
                        val ok = runCatching { s.driftReelectPeer() }.getOrDefault(false)
                        drainHubUnauthorizedIfNeeded(s)
                        val info = if (ok) runCatching { s.activePeerInfo() }.getOrNull() else null
                        mainHandler.post {
                            if (isSensitiveInput) return@post
                            updateActivePeer(info)
                            refreshLink()
                            renderTopBar()
                        }
                    }
                }
            }
        }
        if (expanded) root?.panel?.setCandidates(candidateItems(), candidateRuby())
        renderTopBar()
    }

    // ------------------------------------------------------------------ keys

    override fun onKey(action: KeyAction) {
        when (action) {
            is KeyAction.Letter -> onLetter(action.ch)
            is KeyAction.T9Digit -> onT9Digit(action.digit)
            KeyAction.T9One -> onT9One()
            is KeyAction.T9LockSyllable -> onT9LockSyllable(action.syllable, action.consumedDigits)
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

    override fun onKeyText(text: String, from: KeyAction) {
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
        undoCommitBuffer.clear()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = true)
        renderTopBar()
        sendDownUpKeyEvents(if (step > 0) KeyEvent.KEYCODE_DPAD_RIGHT else KeyEvent.KEYCODE_DPAD_LEFT)
    }

    override fun onClearComposition() {
        if (!hasComposition()) return
        undoCommitBuffer.clear()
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
        undoCommitBuffer.clear()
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
        undoCommitBuffer.clear()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = false)
        t9JustLocked = false
        t9Digits.append(digit)
        updateComposition()
    }

    private fun onT9One() {
        if (!isT9Active || !hasComposition()) {
            commitSymbol(if (halfPunct) "," else "，")
            return
        }
        if (t9Digits.isNotEmpty() && t9Digits.last() != '\'') {
            t9JustLocked = false
            t9Digits.append('\'')
            updateComposition()
        }
    }

    private fun onT9LockSyllable(syllable: String, consumedDigits: Int) {
        if (!isT9Active) return
        var take = consumedDigits.coerceIn(0, t9Digits.length)
        while (take < t9Digits.length && t9Digits[take] == '\'') take++
        if (take <= 0) return
        t9LockedSyllables.add(syllable)
        t9LockedDigits.add(t9Digits.substring(0, take))
        t9Digits.delete(0, take)
        t9JustLocked = true
        // Invalidate sidebar immediately so rapid double-taps cannot re-lock stale syllable spans.
        t9Sidebar = emptyList()
        t9SidebarConsumed = emptyList()
        t9PinyinDisplay = ""
        clearPartialComposition()
        updateComposition()
    }

    private fun commitSymbol(text: String) {
        if (text.isEmpty()) return
        if (hasComposition()) commitAllComposition()
        undoCommitBuffer.clear()
        lastEnglishSpaceAtElapsed = 0L
        clearPrediction(clearChain = true)
        commitText(text)
        render()
    }

    private fun commitPair(open: String, close: String) {
        if (hasComposition()) commitAllComposition()
        undoCommitBuffer.clear()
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

    private fun onBackspace() {
        if (panel == Panel.SYMBOLS && symbolView == SymbolView.HEX) {
            if (hexDigits.isNotEmpty()) hexDigits.deleteCharAt(hexDigits.length - 1)
            renderTopBar()
            return
        }
        if (t9LockedSyllables.isNotEmpty() || t9Digits.isNotEmpty()) {
            clearPartialComposition()
            if (t9JustLocked && t9LockedSyllables.isNotEmpty()) {
                t9LockedSyllables.removeAt(t9LockedSyllables.size - 1)
                val restored = if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(t9LockedDigits.size - 1) else ""
                t9Digits.insert(0, restored)
                t9JustLocked = false
            } else if (t9Digits.isNotEmpty()) {
                t9Digits.deleteCharAt(t9Digits.length - 1)
                t9JustLocked = false
            } else if (t9LockedSyllables.isNotEmpty()) {
                t9LockedSyllables.removeAt(t9LockedSyllables.size - 1)
                val restored = if (t9LockedDigits.isNotEmpty()) t9LockedDigits.removeAt(t9LockedDigits.size - 1) else ""
                t9Digits.insert(0, restored)
                t9JustLocked = false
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
        if (!isPassword && ImePrefs.undoCommit(this)) {
            val undone = undoCommitBuffer.consumeIfMatching(textBeforeCursor())
            if (undone != null) {
                ownCommitPendingCount += 1
                lastCommitTextLen = 0
                lastCommitAtElapsed = SystemClock.elapsedRealtime()
                val ic = currentInputConnection
                clearPrediction(clearChain = true)
                if (undone.restoresComposition) {
                    clearComposition(clearInline = false)
                    if (undone.restoreComposing26.isNotEmpty()) {
                        composing.append(undone.restoreComposing26)
                    } else {
                        t9LockedSyllables.addAll(undone.restoreT9LockedSyllables)
                        t9LockedDigits.addAll(undone.restoreT9LockedDigits)
                        t9Digits.append(undone.restoreT9Digits)
                        t9JustLocked = false
                    }
                    // Keep delete + restored setComposingText inside a single batch edit so the
                    // host editor does not emit an intermediate non-composing selection event.
                    if (ic != null) {
                        ic.beginBatchEdit()
                        ic.deleteSurroundingText(undone.committedText.length, 0)
                        if (undone.restoreLiteralText.isNotEmpty()) {
                            ic.commitText(undone.restoreLiteralText, 1)
                        }
                        syncInlineComposing()
                        ic.endBatchEdit()
                    }
                    updateComposition()
                } else {
                    if (ic != null) {
                        ic.beginBatchEdit()
                        ic.deleteSurroundingText(undone.committedText.length, 0)
                        if (undone.restoreLiteralText.isNotEmpty()) {
                            ic.commitText(undone.restoreLiteralText, 1)
                        }
                        ic.endBatchEdit()
                    }
                    renderTopBar()
                }
                return
            }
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
                if (ImePrefs.undoCommit(this)) {
                    ownCommitPendingCount += 1
                    lastCommitTextLen = 1
                    lastCommitAtElapsed = now
                    undoCommitBuffer.record(
                        UndoCommitSnapshot(committedText = ". ", restoreLiteralText = " "),
                    )
                } else {
                    undoCommitBuffer.clear()
                }
                refreshAutoCaps()
                return
            }
            lastEnglishSpaceAtElapsed = now
        } else {
            lastEnglishSpaceAtElapsed = 0L
        }
        undoCommitBuffer.clear()
        commitText(" ")
    }

    private fun onEnter() {
        lastEnglishSpaceAtElapsed = 0L
        undoCommitBuffer.clear()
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
            // Enter while composing types the letters themselves (sync T9 decode first so digits don't leak).
            ensureLatestDecodedSync()
            val rawOut = if (composing.isNotEmpty()) {
                composing.toString().replace("'", "")
            } else {
                pinyinDisplay().replace("'", "")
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
            ensureLatestDecodedSync()
            val rawOut = if (composing.isNotEmpty()) {
                composing.toString().replace("'", "")
            } else {
                pinyinDisplay().replace("'", "")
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
     * Inspects `primaryClipDescription` FIRST (never triggers the system paste Toast).
     * Skips password fields, non-text MIME, `EXTRA_IS_SENSITIVE`, and duplicate timestamps before
     * calling `primaryClip`.
     */
    private fun onSystemPrimaryClipChanged(cm: ClipboardManager) {
        val nowElapsed = SystemClock.elapsedRealtime()
        if (!privacyGuard.canObserveClipboard(nowElapsed, isClipSensitive = false) ||
            (!inputViewVisible && !ImePrefs.clipboardSync(this))
        ) {
            return
        }
        val desc = runCatching { cm.primaryClipDescription }.getOrNull() ?: return
        val isText = desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN) ||
            desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)
        if (!isText) return
        val isSensitive = desc.extras?.getBoolean(EXTRA_IS_SENSITIVE_KEY, false) == true
        if (!privacyGuard.canObserveClipboard(nowElapsed, isClipSensitive = isSensitive)) return
        val ts = desc.timestamp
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
            if (!privacyGuard.canObserveClipboard(SystemClock.elapsedRealtime(), isClipSensitive = false)) {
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
                if (!privacyGuard.canObserveClipboard(SystemClock.elapsedRealtime(), isClipSensitive = false) ||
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
        expanded = true
        render()
    }

    override fun onCollapseCandidates() {
        expanded = false
        render()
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
        private const val CRDT_AUTO_SYNC_INTERVAL_MS = 120_000L
        private const val MDNS_COOLDOWN_MS = 15_000L
        private const val CLIPBOARD_POLL_INTERVAL_MS = 1_500L
        private const val CLIPBOARD_PILL_TTL_MS = 15_000L
        private const val LOCAL_COPY_ANTI_LOOP_MS = 2_000L
        private const val EXTRA_IS_SENSITIVE_KEY = "android.content.extra.IS_SENSITIVE"
        private const val LEFT_CONTEXT_CHARS = 32
        private const val REMOTE_TIMEOUT_MS = 120u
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

        fun syncUserDataNowOnActiveService(): Result<Boolean>? {
            val svc = activeServiceRef?.get() ?: return null
            val s = svc.session ?: return null
            if (svc.isSensitiveInput) {
                return Result.failure(IllegalStateException("密码或无痕输入框内禁止网络同步"))
            }
            if (svc.runMode == RunMode.LOCAL_ONLY) {
                return Result.failure(IllegalStateException("当前处于仅本机离线模式"))
            }
            return runCatching {
                val changed = try {
                    s.syncUserDataNow()
                } finally {
                    svc.drainHubUnauthorizedIfNeeded(s)
                }
                if (s.hasDirtyUserData() && !svc.userDataExecutor.isShutdown) {
                    svc.userDataExecutor.submit<Unit> {
                        if (s.hasDirtyUserData()) {
                            val snap = s.exportUserDataSnapshot()
                            svc.userDataStore.save(snap.bytes)
                            s.markUserDataSaved(snap.seq)
                        }
                    }.get()
                }
                changed
            }
        }
    }
}
