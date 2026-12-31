package link.socie.ime

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.database.ContentObserver
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.os.SystemClock
import android.provider.Settings
import android.text.InputType
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.Window
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import link.socie.ime.p2p.CollabPeerPresentation
import link.socie.ime.p2p.CrdtV3SyncCommitHelper
import link.socie.ime.p2p.LocalNetworkInterfaceCollector
import link.socie.ime.p2p.MdnsPeerDiscovery
import link.socie.ime.p2p.NetProtocolV2Ui
import link.socie.ime.p2p.PeerChannelLabels
import link.socie.ime.security.KeystoreClipboardStore
import link.socie.ime.security.KeystoreCredentialsStore
import link.socie.ime.security.KeystoreUserDataStore
import link.socie.ime.security.RustlsInit
import link.socie.ime.ui.SegmentedPillBar
import link.socie.ime.ui.SettingsPalette
import link.socie.ime.ui.SettingsSkinCatalog
import link.socie.ime.ui.SettingsUiKit
import link.socie.ime.ui.SettingsUiKit.ButtonStyle
import link.socie.ime.ui.Skins
import link.socie.ime.ui.TactileSwitchView
import uniffi.ime_ffi.HubLinkPollOutcome
import uniffi.ime_ffi.MobileImeSession
import uniffi.ime_ffi.PendingLuaProposalFfi
import uniffi.ime_ffi.RunMode
import uniffi.ime_ffi.TrustedPeerSummary
import uniffi.ime_ffi.connectPairingQr
import uniffi.ime_ffi.generateDeviceCredentials
import uniffi.ime_ffi.inspectPairingQrVersion
import uniffi.ime_ffi.isHubAccountLinked
import uniffi.ime_ffi.listTrustedPeers
import uniffi.ime_ffi.localNetProtocolVersion
import uniffi.ime_ffi.mergeLinkedCredentials
import uniffi.ime_ffi.removeTrustedPeer
import uniffi.ime_ffi.startHubLink
import uniffi.ime_ffi.unlinkHubAccount

/**
 * Launcher entry and keyboard Settings activity.
 *
 * Implements the unified Paper & Ink (Light) / Graphite (Dark) 4-tab design:
 * 外观 | 输入 | 词库 | 协同, with a persistent header try-out bottom sheet.
 */
class SettingsActivity : Activity() {

    private val pairingExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val ioExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val cancelExecutor: ExecutorService = Executors.newSingleThreadExecutor()
    private val collabRefreshSeq = AtomicLong(0L)
    private val mainHandler = Handler(Looper.getMainLooper())
    private var activeHubCancelled: AtomicBoolean? = null
    private var activeHubPollTrigger: (() -> Unit)? = null
    private var activePairingCancelled: AtomicBoolean? = null
    private var activePairingCancelFn: (() -> Unit)? = null
    private val openDialogs = ArrayList<Dialog>()

    private data class CollabSnapshot(
        val peers: List<TrustedPeerSummary>,
        val currentAddr: String,
        val hubLinked: Boolean,
        val pendingLua: PendingLuaProposalFfi?,
        val legacyCredentialsVersion: Int?,
        val futureCredentialsVersion: Int?,
        val lastFailReason: String,
    )

    private fun submitSafe(executor: ExecutorService, block: () -> Unit) {
        if (executor.isShutdown) return
        try {
            executor.execute(block)
        } catch (_: RejectedExecutionException) {
            // Activity is tearing down; drop late background work cleanly.
        }
    }

    private fun dispatchCancelSafe(action: () -> Unit) {
        val submitted = if (!cancelExecutor.isShutdown) {
            runCatching {
                cancelExecutor.execute { runCatching(action) }
            }.isSuccess
        } else {
            false
        }
        if (!submitted) {
            Thread({ runCatching(action) }, "cnime-late-cancel").apply {
                isDaemon = true
                start()
            }
        }
    }

    private fun showSecureDialog(dlg: Dialog): Dialog {
        dlg.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        trackDialog(dlg)
        dlg.show()
        return dlg
    }

    private lateinit var credentialsStore: KeystoreCredentialsStore
    private lateinit var palette: SettingsPalette
    private lateinit var ui: SettingsUiKit
    private var effectiveDark: Boolean = false
    private var activeTabIndex: Int = TAB_APPEARANCE
    private var versionName: String = "0.1.0"
    private var localProtoVersion: Int = NetProtocolV2Ui.EXPECTED_NET_PROTOCOL_VERSION

    private lateinit var mainScrollView: ScrollView
    private lateinit var headerSubtitleView: TextView
    private lateinit var navTabBar: SegmentedPillBar
    private val tabContainers = ArrayList<LinearLayout>(4)

    // Readiness card & onboarding wizard state
    private lateinit var readinessContainer: LinearLayout
    private var readinessExpanded: Boolean = false
    private var onboardingFlow = ImeOnboardingFlow()
    private var lastRenderedReadiness: ReadinessRenderState? = null
    private var pendingPickerRunnable: Runnable? = null
    private var delayedReadinessRefreshRunnable: Runnable? = null
    private var imeSettingsObserverRegistered: Boolean = false

    private data class ReadinessRenderState(
        val enabled: Boolean,
        val isDefault: Boolean,
        val expanded: Boolean,
        val misTapHint: Boolean,
    )

    private val imeSettingsObserver = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean) {
            if (!isFinishing && !isDestroyed) {
                refreshReadinessCard()
            }
        }
    }

    // Live-synced controls
    private val skinTileViews = LinkedHashMap<Int, LinearLayout>()
    private var zhLayoutSeg: SegmentedPillBar? = null
    private var heightSeg: SegmentedPillBar? = null
    private var themeSeg: SegmentedPillBar? = null
    private var runModeSeg: SegmentedPillBar? = null
    private var runModeHintView: TextView? = null
    private var clipboardSwitch: TactileSwitchView? = null
    private var traditionalSwitch: TactileSwitchView? = null
    private var fuzzyInitialsSwitch: TactileSwitchView? = null
    private var fuzzyFinalsSwitch: TactileSwitchView? = null
    private var fuzzyStatusBadge: TextView? = null
    private var customPhraseCountBadge: TextView? = null

    private lateinit var customPhrasesContainer: LinearLayout
    private lateinit var hubContainer: LinearLayout
    private lateinit var peersContainer: LinearLayout

    private var tryoutOrientationBtn: TextView? = null
    private var refreshTryoutLayout: (() -> Unit)? = null

    private val activePeerSyncListener: () -> Unit = {
        if (!isFinishing && !isDestroyed) {
            runOnUiThread {
                if (!isFinishing && !isDestroyed) refreshCollabSectionsAsync()
            }
        }
    }

    private var syncingFromPrefs = false
    private val prefsSyncListener = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (isFinishing || isDestroyed) return@OnSharedPreferenceChangeListener
        when (key) {
            ImePrefs.KEY_ZH_LAYOUT,
            ImePrefs.KEY_SKIN,
            ImePrefs.KEY_HEIGHT_PRESET,
            ImePrefs.KEY_TRADITIONAL,
            ImePrefs.KEY_FUZZY_INITIALS,
            ImePrefs.KEY_FUZZY_FINALS,
            ImePrefs.KEY_CUSTOM_PHRASES,
            ImePrefs.KEY_CLIPBOARD_SYNC,
            -> runOnUiThread { syncControlsFromPrefs() }
            ImePrefs.KEY_RUN_MODE,
            ImePrefs.KEY_P2P_RELOAD_SEQ,
            -> runOnUiThread {
                syncControlsFromPrefs()
                refreshCollabSectionsAsync()
            }
            ImePrefs.KEY_THEME -> runOnUiThread {
                if (resolveEffectiveDark() != effectiveDark) {
                    recreateWithTab()
                } else {
                    syncControlsFromPrefs()
                }
            }
        }
    }

    private fun trackDialog(dlg: Dialog): Dialog {
        openDialogs.removeAll { !it.isShowing }
        openDialogs.add(dlg)
        return dlg
    }

    private fun dismissDialog(dlg: Dialog) {
        openDialogs.remove(dlg)
        runCatching { dlg.dismiss() }
    }

    private fun resolveEffectiveDark(): Boolean = when (ImePrefs.themeMode(this)) {
        ImePrefs.THEME_DARK -> true
        ImePrefs.THEME_LIGHT -> false
        else -> (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    }

    private fun recreateWithTab() {
        intent.putExtra(EXTRA_ACTIVE_TAB, activeTabIndex)
        recreate()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putInt(STATE_ACTIVE_TAB, activeTabIndex)
        outState.putBoolean(STATE_AWAITING_ENABLE, onboardingFlow.awaitingEnableSettingsReturn)
        outState.putBoolean(STATE_PENDING_PICKER, onboardingFlow.pendingAutoShowPicker)
        outState.putBoolean(STATE_MISTAP_HINT, onboardingFlow.returnedWithoutEnablingHint)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (CollabPeerPresentation.isHubLinkedReturnUri(intent.data?.scheme, intent.data?.host)) {
            selectTab(TAB_COLLAB, resetScroll = false)
            handleHubLinkedDeepLinkReturn()
            return
        }
        val requestedTab = intent.getIntExtra(EXTRA_ACTIVE_TAB, -1)
        if (requestedTab in 0..3) {
            selectTab(requestedTab, resetScroll = true)
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        updateTryoutOrientationButtonLabel()
        refreshTryoutLayout?.invoke()
        if (ImePrefs.themeMode(this) == ImePrefs.THEME_FOLLOW_SYSTEM) {
            val systemDark = (newConfig.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
            if (systemDark != effectiveDark) {
                recreateWithTab()
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        RustlsInit.ensureInitialized(this)
        credentialsStore = KeystoreCredentialsStore(applicationContext)
        versionName = runCatching {
            packageManager.getPackageInfo(packageName, 0).versionName
        }.getOrNull() ?: "0.1.0"
        localProtoVersion = runCatching {
            localNetProtocolVersion().toInt()
        }.getOrDefault(NetProtocolV2Ui.EXPECTED_NET_PROTOCOL_VERSION)

        val launchedFromHubReturn =
            CollabPeerPresentation.isHubLinkedReturnUri(intent?.data?.scheme, intent?.data?.host)
        activeTabIndex = if (launchedFromHubReturn) {
            TAB_COLLAB
        } else {
            savedInstanceState?.getInt(
                STATE_ACTIVE_TAB,
                intent.getIntExtra(EXTRA_ACTIVE_TAB, TAB_APPEARANCE),
            ) ?: intent.getIntExtra(EXTRA_ACTIVE_TAB, TAB_APPEARANCE)
        }
        activeTabIndex = activeTabIndex.coerceIn(0, 3)

        if (savedInstanceState != null) {
            onboardingFlow = ImeOnboardingFlow(
                awaitingEnableSettingsReturn = savedInstanceState.getBoolean(STATE_AWAITING_ENABLE, false),
                pendingAutoShowPicker = savedInstanceState.getBoolean(STATE_PENDING_PICKER, false),
                returnedWithoutEnablingHint = savedInstanceState.getBoolean(STATE_MISTAP_HINT, false),
            )
        }

        effectiveDark = resolveEffectiveDark()
        palette = SettingsPalette.of(effectiveDark)
        ui = SettingsUiKit(this, palette)

        configureSystemBars()

        val rootShell = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(palette.pageBg)
        }

        // 1. Pinned Top Brand Header + 4-Tab Segmented Navigation
        val headerBlock = buildPinnedHeader()
        rootShell.addView(
            headerBlock,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ),
        )

        // 2. Scrollable 4-Tab Content Area
        val scrollBody = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(ui.dp(16f), ui.dp(4f), ui.dp(16f), ui.dp(28f))
        }

        tabContainers.clear()
        val tab0 = buildAppearanceTab()
        val tab1 = buildTypingTab()
        val tab2 = buildLexiconTab()
        val tab3 = buildCollabTab()
        listOf(tab0, tab1, tab2, tab3).forEach { container ->
            tabContainers += container
            scrollBody.addView(
                container,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ),
            )
        }

        mainScrollView = ScrollView(this).apply {
            isFillViewport = true
            isVerticalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
            addView(scrollBody)
        }
        rootShell.addView(
            mainScrollView,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f,
            ),
        )

        val navBarScrim = View(this).apply {
            setBackgroundColor(palette.pageBg)
        }
        rootShell.addView(
            navBarScrim,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
            ),
        )

        val baseH = ui.dp(16f)
        val baseHeaderTop = ui.dp(10f)
        val baseHeaderBottom = ui.dp(8f)
        val baseScrollTop = ui.dp(4f)
        val baseScrollBottom = ui.dp(20f)
        ViewCompat.setOnApplyWindowInsetsListener(rootShell) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            headerBlock.setPadding(baseH + bars.left, baseHeaderTop + bars.top, baseH + bars.right, baseHeaderBottom)
            scrollBody.setPadding(baseH + bars.left, baseScrollTop, baseH + bars.right, baseScrollBottom)
            navBarScrim.layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                bars.bottom,
            )
            insets
        }

        setContentView(rootShell)
        selectTab(activeTabIndex, resetScroll = false)
        ImePrefs.registerListener(this, prefsSyncListener)
        ImePrefs.addActivePeerListener(activePeerSyncListener)
        if (launchedFromHubReturn) {
            mainHandler.post {
                if (!isFinishing && !isDestroyed) {
                    handleHubLinkedDeepLinkReturn()
                }
            }
        }
    }

    private fun configureSystemBars() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
        @Suppress("DEPRECATION")
        window.statusBarColor = Color.TRANSPARENT
        @Suppress("DEPRECATION")
        window.navigationBarColor = Color.TRANSPARENT
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.isAppearanceLightStatusBars = !effectiveDark
        controller.isAppearanceLightNavigationBars = !effectiveDark
    }

    private fun buildPinnedHeader(): LinearLayout {
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(palette.pageBg)
            setPadding(ui.dp(16f), ui.dp(10f), ui.dp(16f), ui.dp(8f))
        }

        val brandRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        brandRow.addView(ui.pandaBadge(38f, 11f))

        val titleCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(ui.label(getString(R.string.app_name), 17.5f, palette.ink, bold = true))
            headerSubtitleView = ui.label(subtitleForTab(activeTabIndex), 11.5f, palette.inkMuted, mono = activeTabIndex == TAB_APPEARANCE).apply {
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
            }
            addView(
                headerSubtitleView,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(1.5f) },
            )
        }
        brandRow.addView(
            titleCol,
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = ui.dp(10f)
                marginEnd = ui.dp(10f)
            },
        )

        val tryoutBtn = ui.label(">_ 试打", 12.5f, palette.ink, bold = true, mono = true).apply {
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            minHeight = ui.dp(34f)
            setPadding(ui.dp(12f), ui.dp(6f), ui.dp(12f), ui.dp(6f))
            background = ui.rippleRoundedBg(palette.cardBg, 17f, palette.stroke, 1f)
            setOnClickListener { showTryoutBottomSheet() }
        }
        brandRow.addView(tryoutBtn)
        header.addView(brandRow)

        navTabBar = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = listOf("外观", "输入", "词库", "协同"),
            initialIndex = activeTabIndex,
            compact = false,
            accentActiveInDark = true,
        ) { idx ->
            selectTab(idx, resetScroll = true)
        }
        header.addView(
            navTabBar,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = ui.dp(10f) },
        )

        return header
    }

    private fun subtitleForTab(tab: Int): String = when (tab) {
        TAB_APPEARANCE -> "v$versionName · 全拼本地优先"
        TAB_TYPING -> "输入与解码增强"
        TAB_LEXICON -> "短语 · 个人学习 · 配置备份"
        else -> "后量子 P2P 算力协同 · ${NetProtocolV2Ui.formatProtocolHeaderBadge(localProtoVersion)}"
    }

    private fun selectTab(index: Int, resetScroll: Boolean) {
        activeTabIndex = index.coerceIn(0, 3)
        if (::navTabBar.isInitialized && navTabBar.currentIndex() != activeTabIndex) {
            navTabBar.setSelectedIndex(activeTabIndex, notify = false)
        }
        tabContainers.forEachIndexed { idx, view ->
            view.visibility = if (idx == activeTabIndex) View.VISIBLE else View.GONE
        }
        if (::headerSubtitleView.isInitialized) {
            headerSubtitleView.text = subtitleForTab(activeTabIndex)
            headerSubtitleView.typeface = if (activeTabIndex == TAB_APPEARANCE) Typeface.MONOSPACE else Typeface.DEFAULT
        }
        if (resetScroll && ::mainScrollView.isInitialized) {
            mainScrollView.scrollTo(0, 0)
        }
    }

    // -----------------------------------------------------------------------------------------
    // Tab 0 · 外观
    // -----------------------------------------------------------------------------------------

    private fun buildAppearanceTab(): LinearLayout {
        val page = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // 1. Live IME readiness card (compact when ready, actionable when onboarding needed)
        readinessContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        page.addView(
            readinessContainer,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = ui.dp(6f) },
        )
        refreshReadinessCard()

        // 2. Visual skin cards (2 featured + 3 compact)
        val skinsCard = ui.card()
        skinsCard.addView(
            ui.cardHeader(
                title = "键盘皮肤",
                subtitleText = if (effectiveDark) "深浅自动适配" else "26 键与 9 宫格同步生效",
            ),
        )

        skinTileViews.clear()
        val selectedSkin = ImePrefs.skin(this)

        val featuredRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            isBaselineAligned = false
        }
        val featuredMetas = SettingsSkinCatalog.ITEMS.filter { it.featured }
        featuredMetas.forEachIndexed { idx, meta ->
            val tile = buildFeaturedSkinTile(meta)
            skinTileViews[meta.skinId] = tile
            featuredRow.addView(
                tile,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f).apply {
                    if (idx > 0) marginStart = ui.dp(10f)
                },
            )
        }
        skinsCard.addView(
            featuredRow,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = ui.dp(12f) },
        )

        val compactRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            isBaselineAligned = false
        }
        val compactMetas = SettingsSkinCatalog.ITEMS.filter { !it.featured }
        compactMetas.forEachIndexed { idx, meta ->
            val tile = buildCompactSkinTile(meta)
            skinTileViews[meta.skinId] = tile
            compactRow.addView(
                tile,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    if (idx > 0) marginStart = ui.dp(8f)
                },
            )
        }
        skinsCard.addView(
            compactRow,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = ui.dp(8f) },
        )
        applySkinSelectionVisuals(selectedSkin)
        page.addView(skinsCard, ui.cardMarginParams(12f))

        // 3. Layout, height & theme specs card
        val specCard = ui.card()
        specCard.addView(ui.cardHeader("键盘布局与规格"))

        val layoutSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = listOf("26 键全拼", "9 宫格 T9"),
            initialIndex = ImePrefs.zhLayout(this),
            compact = true,
        ) { idx ->
            if (!syncingFromPrefs) ImePrefs.setZhLayout(this, idx)
        }
        zhLayoutSeg = layoutSeg
        specCard.addView(specRow("中文键盘", layoutSeg), ui.cardMarginParams(12f))

        specCard.addView(ui.divider(10f))

        val hSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = KeyHeightPreset.NAMES,
            initialIndex = ImePrefs.heightPreset(this),
            compact = true,
        ) { idx ->
            if (!syncingFromPrefs) ImePrefs.setHeightPreset(this, idx)
        }
        heightSeg = hSeg
        specCard.addView(specRow("键盘高度", hSeg))

        specCard.addView(ui.divider(10f))

        val tSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = listOf("跟随系统", "浅色", "深色"),
            initialIndex = ImePrefs.themeMode(this).coerceIn(0, 2),
            compact = true,
        ) { idx ->
            if (!syncingFromPrefs) {
                ImePrefs.setThemeMode(this, idx)
                if (resolveEffectiveDark() != effectiveDark) {
                    recreateWithTab()
                }
            }
        }
        themeSeg = tSeg
        specCard.addView(specRow("深浅外观", tSeg))
        page.addView(specCard, ui.cardMarginParams(12f))

        // 4. Tactile feedback card
        val hapticsCard = ui.card()
        hapticsCard.addView(ui.cardHeader("按键触感反馈"))
        val (vibRow, _) = ui.switchRow(
            title = "按键震动反馈",
            subtitle = "敲击与长按弹出气泡时提供轻微触感",
            checked = ImePrefs.haptics(this),
        ) { on -> ImePrefs.setHaptics(this, on) }
        hapticsCard.addView(vibRow, ui.cardMarginParams(8f))
        hapticsCard.addView(ui.divider(8f))
        val (sndRow, _) = ui.switchRow(
            title = "按键点击音效",
            subtitle = "跟随系统音量与静音模式自动静音",
            checked = ImePrefs.sound(this),
        ) { on -> ImePrefs.setSound(this, on) }
        hapticsCard.addView(sndRow)
        page.addView(hapticsCard, ui.cardMarginParams(12f))

        return page
    }

    private fun closeButton(dlg: Dialog): View =
        ui.pillButton("×", ButtonStyle.GHOST, compact = true) { dismissDialog(dlg) }.apply {
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 20f)
        }

    private fun specRow(title: String, control: View): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = ui.dp(40f)
        addView(
            ui.label(title, 14f, palette.ink),
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = ui.dp(8f)
            },
        )
        addView(control)
    }

    private fun buildFeaturedSkinTile(meta: link.socie.ime.ui.SkinCardMeta): LinearLayout {
        val skinName = Skins.NAMES[meta.skinId]
        val theme = Skins.of(meta.skinId, effectiveDark)
        val swatches = SettingsSkinCatalog.swatchesFor(meta.skinId, effectiveDark)
        val rimColor = theme.keyBorder ?: if (effectiveDark) 0xFF474C5C.toInt() else 0xFFD2CEC5.toInt()

        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            isClickable = true
            isFocusable = true
            setPadding(ui.dp(12f), ui.dp(11f), ui.dp(12f), ui.dp(11f))

            val topRow = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                addView(
                    ui.label(skinName, 14f, palette.ink, bold = true),
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
                )
                if (meta.badge != null) {
                    val badgeView = if (meta.badgeIsInfo) {
                        ui.badge(meta.badge, palette.infoBg, palette.infoFg, palette.infoBorder)
                    } else {
                        ui.badge(meta.badge, palette.sunkenBg, palette.inkMuted, palette.stroke)
                    }
                    addView(badgeView)
                }
            }
            addView(topRow)

            val swatchRow = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            swatches.forEachIndexed { idx, color ->
                swatchRow.addView(
                    ui.swatchDot(color, rimColor, 14f),
                    LinearLayout.LayoutParams(ui.dp(14f), ui.dp(14f)).apply {
                        if (idx > 0) marginStart = ui.dp(5f)
                    },
                )
            }
            addView(
                swatchRow,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(9f) },
            )

            addView(
                ui.label(
                    if (effectiveDark) meta.darkSubtitle else meta.lightSubtitle,
                    11.5f,
                    palette.inkMuted,
                ).apply {
                    maxLines = 2
                    ellipsize = TextUtils.TruncateAt.END
                },
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(8f) },
            )

            setOnClickListener { selectSkinFromUi(meta.skinId) }
        }
    }

    private fun buildCompactSkinTile(meta: link.socie.ime.ui.SkinCardMeta): LinearLayout {
        val skinName = Skins.NAMES[meta.skinId]
        val theme = Skins.of(meta.skinId, effectiveDark)
        val swatches = SettingsSkinCatalog.swatchesFor(meta.skinId, effectiveDark)
        val rimColor = theme.keyBorder ?: if (effectiveDark) 0xFF4B5060.toInt() else 0xFFD2CEC5.toInt()

        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            isClickable = true
            isFocusable = true
            setPadding(ui.dp(10f), ui.dp(9f), ui.dp(10f), ui.dp(9f))

            addView(ui.label(skinName, 13f, palette.ink, bold = true))

            val swatchRow = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            swatches.forEachIndexed { idx, color ->
                swatchRow.addView(
                    ui.swatchDot(color, rimColor, 12f),
                    LinearLayout.LayoutParams(ui.dp(12f), ui.dp(12f)).apply {
                        if (idx > 0) marginStart = ui.dp(4f)
                    },
                )
            }
            addView(
                swatchRow,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(7f) },
            )

            setOnClickListener { selectSkinFromUi(meta.skinId) }
        }
    }

    private fun selectSkinFromUi(skinId: Int) {
        applySkinSelectionVisuals(skinId)
        if (!syncingFromPrefs) ImePrefs.setSkin(this, skinId)
    }

    private fun applySkinSelectionVisuals(selectedSkinId: Int) {
        val idleFill = if (effectiveDark) 0xFF21242D.toInt() else 0xFFFAF9F6.toInt()
        for ((skinId, tile) in skinTileViews) {
            val active = skinId == selectedSkinId
            tile.background = ui.rippleRoundedBg(
                fill = if (active) palette.accentSoftBg else idleFill,
                radiusDp = 12f,
                strokeColor = if (active) palette.accentSoftBorder else palette.stroke,
                strokeWidthDp = if (active) 2f else 1f,
            )
        }
    }

    private fun readImeReadiness(): Pair<Boolean, Boolean> {
        val imm = getSystemService(INPUT_METHOD_SERVICE) as? InputMethodManager
        val enabled = runCatching {
            imm?.enabledInputMethodList?.any { it.packageName == packageName } == true
        }.getOrDefault(false)
        val defaultId = runCatching {
            Settings.Secure.getString(contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD)
        }.getOrNull().orEmpty()
        val isDefault = defaultId.startsWith("$packageName/")
        return enabled to isDefault
    }

    private fun maybeScheduleAutoPicker() {
        val (enabled, isDefault) = readImeReadiness()
        if (!onboardingFlow.consumePendingAutoShowPicker(enabled, isDefault)) return
        pendingPickerRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            pendingPickerRunnable = null
            if (isFinishing || isDestroyed || !hasWindowFocus()) return@Runnable
            val (nowEnabled, nowDefault) = readImeReadiness()
            if (nowEnabled && !nowDefault) {
                val imm = getSystemService(INPUT_METHOD_SERVICE) as? InputMethodManager
                imm?.showInputMethodPicker()
            }
        }
        pendingPickerRunnable = r
        mainHandler.postDelayed(r, AUTO_PICKER_DELAY_MS)
    }

    private fun refreshReadinessCard(force: Boolean = false) {
        if (!::readinessContainer.isInitialized) return

        val imm = getSystemService(INPUT_METHOD_SERVICE) as? InputMethodManager
        val (enabled, isDefault) = readImeReadiness()
        val allReady = enabled && isDefault
        val showMisTapHint = !enabled && onboardingFlow.returnedWithoutEnablingHint
        val nextState = ReadinessRenderState(
            enabled = enabled,
            isDefault = isDefault,
            expanded = readinessExpanded,
            misTapHint = showMisTapHint,
        )
        if (!force && lastRenderedReadiness == nextState) return
        lastRenderedReadiness = nextState
        readinessContainer.removeAllViews()

        if (allReady && !readinessExpanded) {
            val card = ui.card(
                fill = palette.okBg,
                stroke = palette.okBorder,
                padH = 14f,
                padV = 11f,
                radiusDp = 14f,
            )
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                addView(
                    ui.badge("● 已就绪", palette.okChipBg, palette.okFg, palette.okBorder),
                )
                addView(
                    ui.label("已启用并设为默认输入法", 13.5f, palette.ink, bold = true).apply {
                        maxLines = 1
                        ellipsize = TextUtils.TruncateAt.END
                    },
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                        marginStart = ui.dp(9f)
                        marginEnd = ui.dp(6f)
                    },
                )
                addView(
                    ui.pillButton("切换", ButtonStyle.GHOST, compact = true) {
                        imm?.showInputMethodPicker()
                    },
                )
            }
            card.addView(row)
            card.setOnLongClickListener {
                readinessExpanded = true
                refreshReadinessCard()
                true
            }
            readinessContainer.addView(card)
        } else {
            val card = ui.card(
                fill = if (allReady) palette.okBg else palette.warnBg,
                stroke = if (allReady) palette.okBorder else palette.warnBorder,
                padH = 14f,
                padV = 12f,
                radiusDp = 14f,
            )
            val topTitle = if (allReady) "输入法已就绪" else "完成两步即可开始打字"
            val collapseAction = if (allReady) {
                ui.pillButton("收起", ButtonStyle.GHOST, compact = true) {
                    readinessExpanded = false
                    refreshReadinessCard()
                }
            } else {
                null
            }
            card.addView(ui.cardHeader(topTitle, trailingView = collapseAction))

            fun stepChip(ok: Boolean, text: String): TextView =
                ui.label(text, 12.5f, if (ok) palette.okFg else palette.warnFg, bold = true).apply {
                    setPadding(ui.dp(10f), ui.dp(6f), ui.dp(10f), ui.dp(6f))
                    background = ui.roundedBg(
                        if (ok) palette.okChipBg else palette.cardBg,
                        9f,
                        if (ok) palette.okBorder else palette.warnBorder,
                        1f,
                    )
                }

            card.addView(
                stepChip(enabled, if (enabled) "✓ 步骤 1：已在系统输入法中启用" else "○ 步骤 1：尚未在系统输入法中启用"),
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(8f) },
            )
            card.addView(
                stepChip(isDefault, if (isDefault) "✓ 步骤 2：当前已选为默认输入法" else "○ 步骤 2：尚未切换为当前默认输入法"),
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(6f) },
            )

            if (!allReady) {
                val hintText = when {
                    showMisTapHint ->
                        "刚才未启用即返回了：请在系统「屏幕键盘」页点击「当码农想要个输入法」最右侧开关（勿点左侧名称文字），连点 2 次「确定」后返回即可。"
                    !enabled ->
                        "提示：进入「屏幕键盘」后，请点最右侧开关并确认 2 次（点文字会直接返回）；启用后返回将自动弹出切换窗口。"
                    else ->
                        "已启用！点下方「2. 切换为默认」，在系统弹窗中选择「拼音（码农协同）」即可开始打字。"
                }
                val hintView = ui.label(
                    hintText,
                    11.5f,
                    if (showMisTapHint) palette.warnFg else palette.inkSecondary,
                    bold = showMisTapHint,
                ).apply {
                    setLineSpacing(ui.dp(2f).toFloat(), 1f)
                    if (showMisTapHint) {
                        setPadding(ui.dp(10f), ui.dp(7f), ui.dp(10f), ui.dp(7f))
                        background = ui.roundedBg(palette.cardBg, 9f, palette.warnBorder, 1f)
                    }
                }
                card.addView(
                    hintView,
                    LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT,
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { topMargin = ui.dp(8f) },
                )
            }

            val btns = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
            }
            btns.addView(
                ui.pillButton("1. 启用输入法", if (!enabled) ButtonStyle.PRIMARY else ButtonStyle.SECONDARY, compact = true) {
                    val (curEnabled, _) = readImeReadiness()
                    runCatching {
                        startActivity(Intent(Settings.ACTION_INPUT_METHOD_SETTINGS))
                    }.onSuccess {
                        onboardingFlow.onLaunchEnableSettings(curEnabled)
                    }.onFailure {
                        Toast.makeText(this, "无法打开系统输入法设置页", Toast.LENGTH_SHORT).show()
                    }
                },
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = ui.dp(8f)
                },
            )
            btns.addView(
                ui.pillButton("2. 切换为默认", if (enabled && !isDefault) ButtonStyle.PRIMARY else ButtonStyle.SECONDARY, compact = true) {
                    val (curEnabled, _) = readImeReadiness()
                    when (onboardingFlow.onStep2Clicked(curEnabled)) {
                        ImeOnboardingFlow.Step2Action.SHOW_PICKER -> {
                            imm?.showInputMethodPicker()
                        }
                        ImeOnboardingFlow.Step2Action.REQUIRE_STEP1 -> {
                            Toast.makeText(
                                this,
                                "请先点「1. 启用输入法」，在系统列表最右侧打开开关",
                                Toast.LENGTH_LONG,
                            ).show()
                        }
                    }
                },
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
            )
            card.addView(
                btns,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = ui.dp(10f) },
            )
            readinessContainer.addView(card)
        }
    }

    // -----------------------------------------------------------------------------------------
    // Tab 1 · 输入
    // -----------------------------------------------------------------------------------------

    private fun buildTypingTab(): LinearLayout {
        val page = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // 1. Traditional Chinese & Inline composing & Pinyin symbols
        val scriptCard = ui.card()
        scriptCard.addView(
            ui.cardHeader(
                title = "简繁转换与组词预览",
                trailingView = ui.badge("OpenCC S2T", palette.sunkenBg, palette.inkSecondary, palette.stroke, mono = true),
            ),
        )
        val (tradRow, tradSw) = ui.switchRow(
            title = "繁体中文输出",
            subtitle = "词级简繁转换 · 顶栏「简/繁」胶囊随时快切",
            checked = ImePrefs.traditionalOutput(this),
        ) { on ->
            if (!syncingFromPrefs) ImePrefs.setTraditionalOutput(this, on)
        }
        traditionalSwitch = tradSw
        scriptCard.addView(tradRow, ui.cardMarginParams(10f))
        scriptCard.addView(ui.divider(8f))

        val (inlineRow, _) = ui.switchRow(
            title = "输入框内联拼音预览",
            subtitle = "在文本框光标处实时显示带分词拼音，点空白处收起",
            checked = ImePrefs.inlineComposing(this),
        ) { on -> ImePrefs.setInlineComposing(this, on) }
        scriptCard.addView(inlineRow)
        scriptCard.addView(ui.divider(8f))

        val (symRow, _) = ui.switchRow(
            title = "打拼音出表情和符号",
            subtitle = "xiaolian → 😊，jiantou → →，本地查表不上传",
            checked = ImePrefs.pinyinSymbols(this),
        ) { on -> ImePrefs.setPinyinSymbols(this, on) }
        scriptCard.addView(symRow)
        page.addView(scriptCard, ui.cardMarginParams(6f))

        // 2. Fuzzy Pinyin card
        val fuzzyCard = ui.card()
        val fBadge = ui.badge("", palette.sunkenBg, palette.inkMuted, palette.stroke)
        fuzzyStatusBadge = fBadge
        fuzzyCard.addView(ui.cardHeader("模糊音（桌面同源策略）", trailingView = fBadge))

        val (fiRow, fiSw) = ui.switchRow(
            title = "声母模糊音",
            subtitle = "z/zh · c/ch · s/sh · n/l（如 zongwen → 中文）",
            checked = ImePrefs.fuzzyInitials(this),
        ) { on ->
            if (!syncingFromPrefs) ImePrefs.setFuzzyInitials(this, on)
            updateFuzzyBadge()
        }
        fuzzyInitialsSwitch = fiSw
        fuzzyCard.addView(fiRow, ui.cardMarginParams(10f))
        fuzzyCard.addView(ui.divider(8f))

        val (ffRow, ffSw) = ui.switchRow(
            title = "韵母模糊音",
            subtitle = "an/ang · en/eng · in/ing · ian/iang · uan/uang",
            checked = ImePrefs.fuzzyFinals(this),
        ) { on ->
            if (!syncingFromPrefs) ImePrefs.setFuzzyFinals(this, on)
            updateFuzzyBadge()
        }
        fuzzyFinalsSwitch = ffSw
        fuzzyCard.addView(ffRow)
        updateFuzzyBadge()
        page.addView(fuzzyCard, ui.cardMarginParams(12f))

        // 3. Editing ergonomics card
        val ergoCard = ui.card()
        ergoCard.addView(ui.cardHeader("编辑与防误触"))
        val (undoRow, _) = ui.switchRow(
            title = "选词上屏后短时退格还原拼音（可选）",
            subtitle = "默认关闭；开启后 2 秒内轻按退格可还原原拼音（不影响英文双击空格句号退格还原）",
            checked = ImePrefs.backspaceRestoresPinyin(this),
        ) { on -> ImePrefs.setBackspaceRestoresPinyin(this, on) }
        ergoCard.addView(undoRow, ui.cardMarginParams(10f))
        ergoCard.addView(ui.divider(8f))

        val (dspRow, _) = ui.switchRow(
            title = "英文双击空格自动句号",
            subtitle = "快速连按空格自动输入「. 」，退格可一键还原",
            checked = ImePrefs.doubleSpacePeriod(this),
        ) { on -> ImePrefs.setDoubleSpacePeriod(this, on) }
        ergoCard.addView(dspRow)
        page.addView(ergoCard, ui.cardMarginParams(12f))

        return page
    }

    private fun updateFuzzyBadge() {
        val badge = fuzzyStatusBadge ?: return
        val count = (if (ImePrefs.fuzzyInitials(this)) 1 else 0) + (if (ImePrefs.fuzzyFinals(this)) 1 else 0)
        if (count > 0) {
            badge.text = "已开 $count 组"
            badge.setTextColor(palette.infoFg)
            badge.background = ui.roundedBg(palette.infoBg, 99f, palette.infoBorder, 1f)
        } else {
            badge.text = "未开启"
            badge.setTextColor(palette.inkMuted)
            badge.background = ui.roundedBg(palette.sunkenBg, 99f, palette.stroke, 1f)
        }
    }

    // -----------------------------------------------------------------------------------------
    // Tab 2 · 词库
    // -----------------------------------------------------------------------------------------

    private fun buildLexiconTab(): LinearLayout {
        val page = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // 1. Custom phrases card
        val phrasesCard = ui.card()
        val headRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val headLeft = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(ui.label("自定义快捷短语", 15.5f, palette.ink, bold = true))
            val cnt = ui.badge("0 / ${CustomPhraseStore.MAX_ENTRIES}", palette.sunkenBg, palette.inkSecondary, palette.stroke, mono = true)
            customPhraseCountBadge = cnt
            addView(
                cnt,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { marginStart = ui.dp(8f) },
            )
        }
        headRow.addView(headLeft, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        headRow.addView(
            ui.pillButton("+ 新增", ButtonStyle.PRIMARY, compact = true) {
                showAddCustomPhraseDialog()
            },
        )
        phrasesCard.addView(headRow)

        customPhrasesContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        phrasesCard.addView(customPhrasesContainer, ui.cardMarginParams(10f))
        phrasesCard.addView(
            ui.label("轻点任意条目可编辑 · 密码框内自动停用且不上传电脑", 11.5f, palette.inkMuted),
            ui.cardMarginParams(10f),
        )
        refreshCustomPhrasesSection()
        page.addView(phrasesCard, ui.cardMarginParams(6f))

        // 2. Personal learning & next-word card
        val learnCard = ui.card()
        learnCard.addView(
            ui.cardHeader(
                title = "个人词库与自学习",
                trailingView = ui.badge("Keystore 加密", palette.okChipBg, palette.okFg, palette.okBorder),
            ),
        )
        val (learnRow, _) = ui.switchRow(
            title = "个人词频与自造词学习",
            subtitle = "密码框物理停用，支持与电脑端 CRDT 合并",
            checked = ImePrefs.learning(this),
        ) { on -> ImePrefs.setLearning(this, on) }
        learnCard.addView(learnRow, ui.cardMarginParams(10f))
        learnCard.addView(ui.divider(8f))

        val (nwRow, _) = ui.switchRow(
            title = "选词后下一词联想",
            subtitle = "端侧零拷贝召回 + PC 神经协同",
            checked = ImePrefs.nextWord(this),
        ) { on -> ImePrefs.setNextWord(this, on) }
        learnCard.addView(nwRow)
        learnCard.addView(ui.divider(10f))

        val clearRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(
                ui.label("清空本地已学词频与上下文记录", 13f, palette.inkSecondary),
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = ui.dp(10f)
                },
            )
            addView(
                ui.pillButton("清空数据", ButtonStyle.DANGER, compact = true) {
                    confirmClearPersonalLearning()
                },
            )
        }
        learnCard.addView(clearRow)
        page.addView(learnCard, ui.cardMarginParams(12f))

        // 3. SAF zero-permission JSON backup card
        val backupCard = ui.card()
        backupCard.addView(
            ui.cardHeader(
                title = "配置备份与恢复 (JSON)",
                trailingView = ui.badge("SAF 零权限", palette.sunkenBg, palette.inkSecondary, palette.stroke),
            ),
        )
        backupCard.addView(
            ui.label(
                "导出皮肤、布局、模糊音与短语；绝不含 P2P 私钥、剪贴板或个人学习加密库。",
                12.5f,
                palette.inkMuted,
            ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
            ui.cardMarginParams(8f),
        )
        val backupBtns = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
        }
        backupBtns.addView(
            ui.pillButton("导出 JSON", ButtonStyle.SECONDARY, compact = true) {
                launchExportBackup()
            },
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = ui.dp(10f)
            },
        )
        backupBtns.addView(
            ui.pillButton("导入 JSON", ButtonStyle.SECONDARY, compact = true) {
                launchImportBackup()
            },
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
        )
        backupCard.addView(backupBtns, ui.cardMarginParams(12f))
        page.addView(backupCard, ui.cardMarginParams(12f))

        return page
    }

    // -----------------------------------------------------------------------------------------
    // Tab 3 · 协同
    // -----------------------------------------------------------------------------------------

    private fun buildCollabTab(): LinearLayout {
        val page = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // 1. Paired peer telemetry card(s)
        peersContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        page.addView(peersContainer, ui.cardMarginParams(6f))

        // 2. Pair new PC & imehub account card
        val pairCard = ui.card()
        pairCard.addView(
            ui.cardHeader(
                title = "绑定新电脑与跨网穿透",
                trailingView = ui.badge(
                    NetProtocolV2Ui.formatProtocolHeaderBadge(localProtoVersion),
                    palette.infoBg,
                    palette.infoFg,
                    palette.infoBorder,
                    mono = true,
                ),
            ),
        )

        val pairBtns = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        pairBtns.addView(
            ui.pillButton("扫码配对电脑", ButtonStyle.PRIMARY, compact = true) {
                @Suppress("DEPRECATION")
                startActivityForResult(Intent(this@SettingsActivity, QrScanActivity::class.java), REQ_QR_SCAN)
            },
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = ui.dp(10f)
            },
        )
        pairBtns.addView(
            ui.pillButton("粘贴链接", ButtonStyle.SECONDARY, compact = true) {
                showManualPairingDialog()
            },
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
        )
        pairCard.addView(pairBtns, ui.cardMarginParams(12f))
        pairCard.addView(ui.divider(12f))

        hubContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        pairCard.addView(hubContainer)
        refreshCollabSectionsAsync()
        page.addView(pairCard, ui.cardMarginParams(12f))

        // 3. Collaboration run mode & opt-in clipboard sync
        val modeCard = ui.card()
        modeCard.addView(ui.cardHeader("协同模式与剪贴板"))

        val curMode = ImePrefs.runModePref(this).coerceIn(0, 3)
        val mSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = listOf("自动", "智能协同", "仅本机", "PC 极客"),
            initialIndex = curMode,
            compact = false,
        ) { idx ->
            ImePrefs.setRunModePref(this, idx)
            runModeHintView?.text = runModeDescription(idx)
        }
        runModeSeg = mSeg
        modeCard.addView(mSeg, ui.cardMarginParams(12f))

        val hintTv = ui.label(runModeDescription(curMode), 12f, palette.inkMuted).apply {
            setLineSpacing(ui.dp(2f).toFloat(), 1f)
        }
        runModeHintView = hintTv
        modeCard.addView(hintTv, ui.cardMarginParams(8f))
        modeCard.addView(ui.divider(10f))

        val (clipRow, clipSw) = ui.switchRow(
            title = "跨端剪贴板同步",
            subtitle = "默认关闭 · 仅入加密历史与顶栏胶囊，绝不覆盖系统剪贴板",
            checked = ImePrefs.clipboardSync(this),
        ) { on -> ImePrefs.setClipboardSync(this, on) }
        clipboardSwitch = clipSw
        modeCard.addView(clipRow)
        page.addView(modeCard, ui.cardMarginParams(12f))

        // 4. About, lexicon & license footer card
        val aboutCard = ui.card(padV = 12f)
        val bundle = runCatching {
            assets.open("lexicon/bundle_id.txt").bufferedReader().use { it.readText().trim() }
        }.getOrNull()
        val topRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(
                ui.label("词库 " + (bundle ?: "内置精简词表"), 13f, palette.ink, bold = true, mono = true).apply {
                    maxLines = 1
                    ellipsize = TextUtils.TruncateAt.END
                },
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = ui.dp(8f)
                },
            )
            addView(ui.badge("GPL-3.0-only", palette.sunkenBg, palette.inkSecondary, palette.stroke, mono = true))
        }
        aboutCard.addView(topRow)
        aboutCard.addView(
            ui.label(
                "网络协议 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)} · Emoji 15.1 & CLDR 45 (Unicode) · pinyin-data (MIT) · 密码框物理断网",
                11.5f,
                palette.inkMuted,
            ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
            ui.cardMarginParams(8f),
        )
        page.addView(aboutCard, ui.cardMarginParams(12f))

        return page
    }

    private fun runModeDescription(mode: Int): String = when (mode) {
        ImePrefs.RUN_MODE_AUTO -> "按本机内存与微基准自动选择最优解码策略，密码框物理断网。"
        ImePrefs.RUN_MODE_SMART -> "局域网优先直连个人电脑加速长句重排；绑定 imehub 后支持跨网 IPv6 / 打洞 / 密文中继，离线自动回退端侧解码。"
        ImePrefs.RUN_MODE_LOCAL -> "完全关闭 P2P 网络，纯本机词库与语言模型零联网运行。"
        else -> "在键盘顶栏显示 ⚡PC 状态与实时重排延迟，便于调试协同链路。"
    }

    // -----------------------------------------------------------------------------------------
    // Bottom Sheet · 键盘试打演练场
    // -----------------------------------------------------------------------------------------

    private fun showTryoutBottomSheet() {
        val dlg = Dialog(this)
        dlg.requestWindowFeature(Window.FEATURE_NO_TITLE)

        var currentKind = 0 // 0=normal, 1=multi, 2=password, 3=number, 4=uri

        val sheet = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = android.graphics.drawable.GradientDrawable().apply {
                setColor(palette.cardBg)
                val r = ui.dp(20f).toFloat()
                cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)
                setStroke(ui.dp(1f), palette.stroke)
            }
        }

        // Top drag handle (hidden in compact landscape so the live EditText stays above the keyboard)
        val dragHandle = View(this).apply {
            background = ui.roundedBg(palette.stroke, 99f)
        }
        sheet.addView(
            dragHandle,
            LinearLayout.LayoutParams(ui.dp(36f), ui.dp(4f)).apply {
                gravity = Gravity.CENTER_HORIZONTAL
                bottomMargin = ui.dp(10f)
            },
        )

        // Header (in landscape, embeds the compact 回到竖屏 + 收起 actions directly on the single header line)
        val subtitleView = ui.label("按需切换输入框类型，实时验证皮肤、简繁与隐私隔离", 12f, palette.inkMuted)
        val headerOrientBtn = ui.pillButton("回到竖屏", ButtonStyle.SECONDARY, compact = true) {
            requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        }
        val headerCloseBtn = ui.pillButton("收起", ButtonStyle.PRIMARY, compact = true) {
            dismissDialog(dlg)
        }
        val portraitCloseX = closeButton(dlg)

        val headRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val titleCol = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.VERTICAL
                addView(ui.label("键盘试打演练场", 15.5f, palette.ink, bold = true))
                addView(subtitleView, ui.cardMarginParams(2f))
            }
            addView(titleCol, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(
                headerOrientBtn,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { marginEnd = ui.dp(6f) },
            )
            addView(headerCloseBtn)
            addView(portraitCloseX)
        }
        sheet.addView(headRow)

        val fieldHost = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val statusHost = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        fun activeSummaryLine(): String {
            val skinName = Skins.NAMES[ImePrefs.skin(this)]
            val layoutName = if (ImePrefs.zhLayout(this) == ImePrefs.ZH_LAYOUT_T9) "9 宫格 T9" else "26 键全拼"
            val scriptName = if (ImePrefs.traditionalOutput(this)) "繁体输出" else "简体输出"
            return "当前激活：$skinName · $layoutName · $scriptName"
        }

        fun renderTryoutKind(kind: Int) {
            currentKind = kind
            if (kind == 2) {
                dlg.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            } else {
                dlg.window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
            val land = isLandscape()
            fieldHost.removeAllViews()
            statusHost.removeAllViews()

            val (fieldLabel, hint, type, lines, mono) = when (kind) {
                1 -> Quintuple(
                    "多行文字（回车换行 · 英文句首自动大写）",
                    "支持回车换行与连续句段试打…",
                    InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES,
                    if (land) 1 else 3,
                    false,
                )
                2 -> Quintuple(
                    "密码框（自动切换安全 26 键 + 数字排）",
                    "输入测试密码…",
                    InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
                    1,
                    true,
                )
                3 -> Quintuple(
                    "数字与小数键盘",
                    "输入数字 3.14159",
                    InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL,
                    1,
                    true,
                )
                4 -> Quintuple(
                    "网址 / ASCII 键盘",
                    "https://imehub.socie.link",
                    InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI,
                    1,
                    true,
                )
                else -> Quintuple(
                    "中文 / 英文混合试打框",
                    "轻触调出码农输入法，试试 ma'nong、模糊音或短语…",
                    InputType.TYPE_CLASS_TEXT,
                    if (land) 1 else 2,
                    false,
                )
            }

            if (!land) {
                fieldHost.addView(ui.label(fieldLabel, 12.5f, palette.inkSecondary, bold = true))
            }
            val edit = ui.styledEditText(hint, type, mono = mono, minLines = lines)
            fieldHost.addView(edit, ui.cardMarginParams(if (land) 0f else 6f))

            if (kind == 2) {
                if (land) {
                    statusHost.addView(
                        ui.label("SAFE-001 已生效：密码框自动断网、停用学习与内联拼音", 11.5f, palette.okFg, bold = true).apply {
                            setPadding(ui.dp(10f), ui.dp(6f), ui.dp(10f), ui.dp(6f))
                            background = ui.roundedBg(palette.okBg, 9f, palette.okBorder, 1f)
                        },
                    )
                } else {
                    statusHost.addView(
                        ui.infoBanner(
                            title = "SAFE-001 物理隐私保护已生效",
                            body = "密码框内自动断网、停用个人学习、停用自定义短语与内联拼音。",
                            bg = palette.okBg,
                            border = palette.okBorder,
                            fg = palette.okFg,
                        ),
                    )
                }
            } else if (!land) {
                statusHost.addView(
                    ui.label(activeSummaryLine(), 11.5f, palette.inkMuted, mono = true).apply {
                        setPadding(ui.dp(10f), ui.dp(8f), ui.dp(10f), ui.dp(8f))
                        background = ui.roundedBg(palette.sunkenBg, 9f)
                    },
                )
            }

            edit.requestFocus()
            edit.post {
                val imm = getSystemService(INPUT_METHOD_SERVICE) as? InputMethodManager
                imm?.showSoftInput(edit, InputMethodManager.SHOW_IMPLICIT)
            }
        }

        val kindSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = listOf("普通", "多行", "密码", "数字", "网址"),
            initialIndex = currentKind,
            compact = false,
        ) { idx ->
            renderTryoutKind(idx)
        }
        sheet.addView(kindSeg, ui.cardMarginParams(10f))
        sheet.addView(fieldHost, ui.cardMarginParams(8f))
        sheet.addView(statusHost, ui.cardMarginParams(8f))

        val footerDivider = ui.divider(12f)
        sheet.addView(footerDivider)

        val footer = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val orientBtn = ui.pillButton(
            text = if (isLandscape()) "回到竖屏" else "横屏试打",
            style = ButtonStyle.SECONDARY,
            compact = true,
        ) {
            requestedOrientation = if (isLandscape()) {
                ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            } else {
                ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            }
        }
        tryoutOrientationBtn = orientBtn
        footer.addView(orientBtn)
        footer.addView(
            View(this),
            LinearLayout.LayoutParams(0, 1, 1f),
        )
        footer.addView(
            ui.pillButton("收起演练场", ButtonStyle.PRIMARY, compact = true) {
                dismissDialog(dlg)
            },
        )
        sheet.addView(footer)

        fun applyOrientationLayout(rerenderField: Boolean) {
            val land = isLandscape()
            sheet.setPadding(
                ui.dp(16f),
                ui.dp(if (land) 8f else 10f),
                ui.dp(16f),
                ui.dp(if (land) 8f else 16f),
            )
            dragHandle.visibility = if (land) View.GONE else View.VISIBLE
            subtitleView.visibility = if (land) View.GONE else View.VISIBLE
            headerOrientBtn.visibility = if (land) View.VISIBLE else View.GONE
            headerCloseBtn.visibility = if (land) View.VISIBLE else View.GONE
            portraitCloseX.visibility = if (land) View.GONE else View.VISIBLE
            footerDivider.visibility = if (land) View.GONE else View.VISIBLE
            footer.visibility = if (land) View.GONE else View.VISIBLE
            if (rerenderField) renderTryoutKind(currentKind)
        }

        applyOrientationLayout(rerenderField = true)
        refreshTryoutLayout = { applyOrientationLayout(rerenderField = true) }

        val sheetScroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
            addView(
                sheet,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                ),
            )
        }

        dlg.setContentView(sheetScroll)
        dlg.setOnDismissListener {
            tryoutOrientationBtn = null
            refreshTryoutLayout = null
        }
        dlg.window?.apply {
            setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
            setGravity(Gravity.BOTTOM)
            setLayout(WindowManager.LayoutParams.MATCH_PARENT, WindowManager.LayoutParams.WRAP_CONTENT)
            @Suppress("DEPRECATION")
            setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        }
        trackDialog(dlg).show()
    }

    private fun isLandscape(): Boolean =
        resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE

    private fun updateTryoutOrientationButtonLabel() {
        tryoutOrientationBtn?.text = if (isLandscape()) "回到竖屏" else "横屏试打"
    }

    private data class Quintuple<A, B, C, D, E>(
        val first: A,
        val second: B,
        val third: C,
        val fourth: D,
        val fifth: E,
    )

    // -----------------------------------------------------------------------------------------
    // Lifecycle & Live Preference Synchronization
    // -----------------------------------------------------------------------------------------

    private fun syncControlsFromPrefs() {
        syncingFromPrefs = true
        try {
            zhLayoutSeg?.setSelectedIndex(ImePrefs.zhLayout(this), notify = false)
            heightSeg?.setSelectedIndex(ImePrefs.heightPreset(this), notify = false)
            themeSeg?.setSelectedIndex(ImePrefs.themeMode(this).coerceIn(0, 2), notify = false)
            applySkinSelectionVisuals(ImePrefs.skin(this))
            traditionalSwitch?.setChecked(ImePrefs.traditionalOutput(this), animate = false, notify = false)
            fuzzyInitialsSwitch?.setChecked(ImePrefs.fuzzyInitials(this), animate = false, notify = false)
            fuzzyFinalsSwitch?.setChecked(ImePrefs.fuzzyFinals(this), animate = false, notify = false)
            val curRunMode = ImePrefs.runModePref(this).coerceIn(0, 3)
            runModeSeg?.setSelectedIndex(curRunMode, notify = false)
            runModeHintView?.text = runModeDescription(curRunMode)
            clipboardSwitch?.setChecked(ImePrefs.clipboardSync(this), animate = false, notify = false)
            updateFuzzyBadge()
            refreshCustomPhrasesSection()
        } finally {
            syncingFromPrefs = false
        }
    }

    override fun onStart() {
        super.onStart()
        if (!imeSettingsObserverRegistered) {
            runCatching {
                contentResolver.registerContentObserver(
                    Settings.Secure.getUriFor(Settings.Secure.DEFAULT_INPUT_METHOD),
                    false,
                    imeSettingsObserver,
                )
                contentResolver.registerContentObserver(
                    Settings.Secure.getUriFor(Settings.Secure.ENABLED_INPUT_METHODS),
                    false,
                    imeSettingsObserver,
                )
                imeSettingsObserverRegistered = true
            }
        }
    }

    override fun onStop() {
        if (imeSettingsObserverRegistered) {
            runCatching { contentResolver.unregisterContentObserver(imeSettingsObserver) }
            imeSettingsObserverRegistered = false
        }
        super.onStop()
    }

    override fun onPause() {
        pendingPickerRunnable?.let { mainHandler.removeCallbacks(it) }
        pendingPickerRunnable = null
        delayedReadinessRefreshRunnable?.let { mainHandler.removeCallbacks(it) }
        delayedReadinessRefreshRunnable = null
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        if (resolveEffectiveDark() != effectiveDark) {
            recreateWithTab()
            return
        }
        syncControlsFromPrefs()
        val (enabled, isDefault) = readImeReadiness()
        when (onboardingFlow.onResume(enabled, isDefault)) {
            ImeOnboardingFlow.ReturnAction.HINT_TAP_RIGHT_SWITCH -> {
                Toast.makeText(
                    this,
                    "尚未启用：请在「屏幕键盘」点最右侧开关开启（点名称文字会直接返回）",
                    Toast.LENGTH_LONG,
                ).show()
            }
            ImeOnboardingFlow.ReturnAction.AUTO_SHOW_PICKER,
            ImeOnboardingFlow.ReturnAction.NONE -> Unit
        }
        refreshReadinessCard()
        if (hasWindowFocus()) {
            maybeScheduleAutoPicker()
        }
        refreshCollabSectionsAsync()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || isFinishing || isDestroyed) return
        refreshReadinessCard()
        delayedReadinessRefreshRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            delayedReadinessRefreshRunnable = null
            if (!isFinishing && !isDestroyed) {
                refreshReadinessCard()
            }
        }
        delayedReadinessRefreshRunnable = r
        mainHandler.postDelayed(r, POST_PICKER_REFRESH_DELAY_MS)
        maybeScheduleAutoPicker()
    }

    override fun onDestroy() {
        ImePrefs.unregisterListener(this, prefsSyncListener)
        ImePrefs.removeActivePeerListener(activePeerSyncListener)
        activeHubCancelled?.set(true)
        activeHubPollTrigger = null
        activePairingCancelled?.set(true)
        activePairingCancelFn?.let { cancelFn ->
            dispatchCancelSafe(cancelFn)
        }
        activePairingCancelFn = null
        for (dlg in openDialogs.toList()) {
            runCatching { dlg.dismiss() }
        }
        openDialogs.clear()
        mainHandler.removeCallbacksAndMessages(null)
        ioExecutor.shutdownNow()
        pairingExecutor.shutdownNow()
        cancelExecutor.shutdown()
        super.onDestroy()
    }

    // -----------------------------------------------------------------------------------------
    // SAF Backup / Restore & QR Activity Results
    // -----------------------------------------------------------------------------------------

    private fun launchExportBackup() {
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "application/json"
            putExtra(Intent.EXTRA_TITLE, "cnime-android-config.json")
        }
        @Suppress("DEPRECATION")
        runCatching { startActivityForResult(intent, REQ_EXPORT_BACKUP) }
            .onFailure { Toast.makeText(this, "无法打开系统文件选择器", Toast.LENGTH_SHORT).show() }
    }

    private fun launchImportBackup() {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(Intent.EXTRA_MIME_TYPES, arrayOf("application/json", "text/plain"))
        }
        @Suppress("DEPRECATION")
        runCatching { startActivityForResult(intent, REQ_IMPORT_BACKUP) }
            .onFailure { Toast.makeText(this, "无法打开系统文件选择器", Toast.LENGTH_SHORT).show() }
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_QR_SCAN && resultCode == QrScanActivity.RESULT_FALLBACK_MANUAL) {
            showManualPairingDialog()
            return
        }
        if (resultCode != RESULT_OK) return
        when (requestCode) {
            REQ_QR_SCAN -> {
                val uri = data?.getStringExtra(QrScanActivity.EXTRA_PAIRING_URI)?.trim().orEmpty()
                if (uri.isNotEmpty()) startPairingFlow(uri)
            }
            REQ_EXPORT_BACKUP -> {
                val uri = data?.data ?: return
                submitSafe(pairingExecutor) {
                    val res = runCatching {
                        val json = ImePrefs.exportBackupJson(applicationContext, versionName)
                        contentResolver.openOutputStream(uri)?.use { out ->
                            out.write(json.toByteArray(Charsets.UTF_8))
                            out.flush()
                        } ?: error("无法写入目标文件")
                    }
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        res.onSuccess {
                            Toast.makeText(this, "已导出配置 JSON", Toast.LENGTH_SHORT).show()
                        }.onFailure { err ->
                            Toast.makeText(this, "导出失败：${err.message}", Toast.LENGTH_LONG).show()
                        }
                    }
                }
            }
            REQ_IMPORT_BACKUP -> {
                val uri = data?.data ?: return
                submitSafe(pairingExecutor) {
                    val res = runCatching {
                        val rawBytes = contentResolver.openInputStream(uri)?.use { input ->
                            val buf = ByteArray(AndroidSettingsBackup.MAX_BACKUP_BYTES + 1)
                            var total = 0
                            while (total < buf.size) {
                                val read = input.read(buf, total, buf.size - total)
                                if (read <= 0) break
                                total += read
                            }
                            if (total > AndroidSettingsBackup.MAX_BACKUP_BYTES) {
                                error("配置文件过大（超过 512 KB）")
                            }
                            buf.copyOf(total)
                        } ?: error("无法读取所选文件")
                        val json = String(rawBytes, Charsets.UTF_8)
                        ImePrefs.importBackupJson(applicationContext, json).getOrThrow()
                    }
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        res.onSuccess { imported ->
                            Toast.makeText(
                                this,
                                "已导入配置（含 ${imported.customPhrases.size} 条自定义短语）",
                                Toast.LENGTH_LONG,
                            ).show()
                            recreateWithTab()
                        }.onFailure { err ->
                            Toast.makeText(this, "导入失败：${err.message}", Toast.LENGTH_LONG).show()
                        }
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Custom Phrases List & Styled Modal
    // -----------------------------------------------------------------------------------------

    private fun refreshCustomPhrasesSection() {
        if (!::customPhrasesContainer.isInitialized) return
        customPhrasesContainer.removeAllViews()
        val phrases = ImePrefs.customPhrases(this)
        customPhraseCountBadge?.text = "${phrases.size} / ${CustomPhraseStore.MAX_ENTRIES}"

        if (phrases.isEmpty()) {
            customPhrasesContainer.addView(
                ui.label("暂无自定义短语，点右上角「+ 新增」添加邮箱或常用片段。", 12.5f, palette.inkMuted).apply {
                    setPadding(ui.dp(12f), ui.dp(12f), ui.dp(12f), ui.dp(12f))
                    background = ui.roundedBg(palette.sunkenBg, 10f)
                },
            )
            return
        }

        phrases.forEachIndexed { idx, phrase ->
            if (idx > 0) customPhrasesContainer.addView(ui.divider(8f))
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(0, ui.dp(2f), 0, ui.dp(2f))
                isClickable = true
                setOnClickListener { showAddCustomPhraseDialog(phrase) }
            }
            val leftCol = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                val metaLine = LinearLayout(this@SettingsActivity).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    addView(ui.label(phrase.abbr, 13f, palette.accent, bold = true, mono = true))
                    addView(
                        ui.label(" · 第 ${phrase.rank} 位", 11.5f, palette.inkMuted, mono = true),
                    )
                }
                addView(metaLine)
                addView(
                    ui.label(phrase.text, 14f, palette.ink).apply {
                        maxLines = 2
                        ellipsize = TextUtils.TruncateAt.END
                    },
                    ui.cardMarginParams(3f),
                )
            }
            row.addView(
                leftCol,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = ui.dp(8f)
                },
            )
            row.addView(
                ui.pillButton("删除", ButtonStyle.GHOST, compact = true) {
                    val updated = CustomPhraseStore.remove(ImePrefs.customPhrases(this), phrase.abbr, phrase.text)
                    ImePrefs.setCustomPhrases(this, updated)
                    refreshCustomPhrasesSection()
                },
            )
            customPhrasesContainer.addView(row)
        }
    }

    private fun showAddCustomPhraseDialog(editing: CustomPhrase? = null) {
        val dlg = Dialog(this)
        dlg.requestWindowFeature(Window.FEATURE_NO_TITLE)

        val modal = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(ui.dp(18f), ui.dp(16f), ui.dp(18f), ui.dp(16f))
            background = ui.roundedBg(palette.cardBg, 18f, palette.stroke, 1f)
        }

        // Header
        val headRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val tCol = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.VERTICAL
                addView(ui.label(if (editing == null) "新增自定义短语" else "编辑自定义短语", 16f, palette.ink, bold = true))
                addView(
                    ui.label("输入字母缩写即可在候选首排展开常用片段", 12f, palette.inkMuted),
                    ui.cardMarginParams(2f),
                )
            }
            addView(tCol, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(closeButton(dlg))
        }
        modal.addView(headRow)
        modal.addView(ui.divider(10f))

        // Abbreviation field (NO_SUGGESTIONS + IMPORTANT_FOR_AUTOFILL_NO prevents password manager prompts)
        modal.addView(ui.label("触发缩写（字母 / 数字）", 12.5f, palette.inkSecondary, bold = true))
        val abbrInput = ui.styledEditText(
            hint = "如 yx / dz / tel",
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS,
            mono = true,
        ).apply {
            if (editing != null) setText(editing.abbr)
        }
        modal.addView(abbrInput, ui.cardMarginParams(6f))

        // Expansion content
        modal.addView(ui.label("展开内容", 12.5f, palette.inkSecondary, bold = true), ui.cardMarginParams(12f))
        val textInput = ui.styledEditText(
            hint = "如常用邮箱、收货地址或签名片段",
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE,
            minLines = 2,
        ).apply {
            if (editing != null) setText(editing.text)
        }
        modal.addView(textInput, ui.cardMarginParams(6f))

        // Rank selector (1, 2, 3, plus current rank if editing 4..9)
        val initialRank = (editing?.rank ?: 1).coerceIn(1, CustomPhraseStore.MAX_RANK)
        val rankChoices = if (initialRank <= 3) listOf(1, 2, 3) else listOf(1, 2, 3, initialRank)
        var selectedRank = initialRank
        val rankSeg = SegmentedPillBar(
            context = this,
            palette = palette,
            labels = rankChoices.map { "第 $it 位" },
            initialIndex = rankChoices.indexOf(initialRank).coerceAtLeast(0),
            compact = true,
        ) { idx ->
            selectedRank = rankChoices[idx]
        }
        modal.addView(specRow("候选排序位次", rankSeg), ui.cardMarginParams(12f))

        // Privacy info banner
        modal.addView(
            ui.infoBanner(
                title = "隐私与本地隔离",
                body = "仅存本机偏好，密码框内自动停用，绝不上传电脑重排。",
                bg = palette.infoBg,
                border = palette.infoBorder,
                fg = palette.infoFg,
            ),
            ui.cardMarginParams(12f),
        )

        // Footer
        val footer = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.END or Gravity.CENTER_VERTICAL
            addView(
                ui.pillButton("取消", ButtonStyle.GHOST, compact = true) { dismissDialog(dlg) }.apply {
                    layoutParams = LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { marginEnd = ui.dp(8f) }
                },
            )
            addView(
                ui.pillButton("保存短语", ButtonStyle.PRIMARY, compact = true) {
                    val abbr = CustomPhraseStore.normalizeAbbr(abbrInput.text.toString())
                    val textVal = CustomPhraseStore.normalizeText(textInput.text.toString())
                    if (abbr.isEmpty() || textVal.isEmpty()) {
                        Toast.makeText(this@SettingsActivity, "请填写有效的字母/数字缩写与非空内容", Toast.LENGTH_SHORT).show()
                        return@pillButton
                    }
                    var list = ImePrefs.customPhrases(this@SettingsActivity)
                    if (editing != null) {
                        list = CustomPhraseStore.remove(list, editing.abbr, editing.text)
                    }
                    list = CustomPhraseStore.upsert(list, abbr, textVal, selectedRank)
                    ImePrefs.setCustomPhrases(this@SettingsActivity, list)
                    refreshCustomPhrasesSection()
                    dismissDialog(dlg)
                },
            )
        }
        modal.addView(footer, ui.cardMarginParams(14f))

        val maxW = (resources.displayMetrics.widthPixels - ui.dp(32f)).coerceAtMost(ui.dp(380f))
        val wrapper = FrameLayout(this).apply {
            addView(modal, FrameLayout.LayoutParams(maxW, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER))
        }
        dlg.setContentView(wrapper)
        dlg.window?.apply {
            setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
            setLayout(WindowManager.LayoutParams.MATCH_PARENT, WindowManager.LayoutParams.WRAP_CONTENT)
            @Suppress("DEPRECATION")
            setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        }
        trackDialog(dlg).show()
    }

    private fun confirmClearPersonalLearning() {
        trackDialog(
            AlertDialog.Builder(this)
                .setTitle("清空个人学习数据")
                .setMessage("确定清空所有已学习的词频、上下文偏好与自造词记录吗？此操作不可撤销。")
                .setPositiveButton("清空") { _, _ ->
                    submitSafe(pairingExecutor) {
                        val learningOn = ImePrefs.learning(applicationContext)
                        val activeRes = CnimeInputMethodService.clearUserDataOnActiveService()
                        val finalRes = activeRes ?: runCatching {
                            val store = KeystoreUserDataStore(applicationContext)
                            val existing = store.load()
                            val tmp = MobileImeSession(RunMode.LOCAL_ONLY)
                            try {
                                runCatching {
                                    tmp.setSyncWatermarksPath(
                                        File(applicationContext.filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).absolutePath,
                                    )
                                }
                                if (existing != null) tmp.loadUserDataBytes(existing)
                                tmp.clearUserData()
                                tmp.setLearningEnabled(learningOn)
                                val snap = tmp.exportUserDataSnapshot()
                                store.save(snap.bytes)
                                tmp.markUserDataSaved(snap.seq)
                                runCatching {
                                    File(applicationContext.filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).delete()
                                }
                            } finally {
                                runCatching { tmp.close() }
                            }
                            KeystoreClipboardStore(applicationContext).clearAll()
                            ImePrefs.bumpClearLearningSeq(applicationContext)
                        }
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            finalRes.onSuccess {
                                Toast.makeText(this@SettingsActivity, "已清空个人学习数据", Toast.LENGTH_SHORT).show()
                            }.onFailure { err ->
                                Toast.makeText(this@SettingsActivity, "清空失败：${err.message}", Toast.LENGTH_LONG).show()
                            }
                        }
                    }
                }
                .setNegativeButton("取消", null)
                .show(),
        )
    }

    // -----------------------------------------------------------------------------------------
    // P2P Pairing, Trusted Peers Telemetry, imehub Account & Lua Review
    // -----------------------------------------------------------------------------------------

    private fun showManualPairingDialog() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val clipText = runCatching {
            val desc = cm?.primaryClipDescription
            val isText = desc != null && (
                desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN) ||
                    desc.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)
                )
            val isSensitive = desc?.extras?.getBoolean(EXTRA_IS_SENSITIVE_KEY, false) == true
            if (isText && !isSensitive) {
                cm?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString()?.trim()
            } else {
                null
            }
        }.getOrNull().orEmpty()
        val input = ui.styledEditText(
            hint = "cnime://pair?v=3&pv=2&...",
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS,
            mono = true,
        ).apply {
            if (clipText.startsWith("cnime://pair?")) setText(clipText)
        }
        val box = FrameLayout(this).apply {
            setPadding(ui.dp(20f), ui.dp(8f), ui.dp(20f), ui.dp(4f))
            addView(input)
        }
        showSecureDialog(
            AlertDialog.Builder(this)
                .setTitle("粘贴电脑配对链接")
                .setMessage("在电脑设置「多端协同与备份 → 配对新手机」点击「复制配对链接」后粘贴到此处（当前协议 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)}）：")
                .setView(box)
                .setPositiveButton("开始配对") { _, _ ->
                    val uri = input.text.toString().trim()
                    if (uri.isEmpty()) {
                        Toast.makeText(this, "请先粘贴配对链接", Toast.LENGTH_SHORT).show()
                    } else if (validatePairingUriOrShowBlockedDialog(uri)) {
                        startPairingFlow(uri)
                    }
                }
                .setNegativeButton("取消", null)
                .create(),
        )
    }

    /**
     * Zero-packet pre-pairing QR/URI protocol version check (`inspectPairingQrVersion`).
     * Blocks incompatible (`v1` / future `v3+`) and malformed URIs immediately with a clear
     * Chinese upgrade dialog before allocating any socket or touching `connectPairingQr`.
     */
    private fun validatePairingUriOrShowBlockedDialog(uri: String): Boolean {
        val status = inspectPairingQrVersion(uri)
        val decision = NetProtocolV2Ui.evaluatePairingQrVersion(status)
        if (decision.allowed) return true
        showSecureDialog(
            AlertDialog.Builder(this)
                .setTitle(decision.title)
                .setMessage(decision.message)
                .setPositiveButton("知道了", null)
                .create(),
        )
        return false
    }

    /**
     * Loads the current v2 `DeviceCredentialsBlob`, or creates a fresh v2 identity ONLY when no
     * blob exists yet (`current == null`) or the stored blob is explicitly confirmed to be a
     * legacy `< localProtoVersion` record. Future `> localProtoVersion` blobs and transient/unknown
     * failures are NEVER overwritten or deleted.
     */
    private fun loadOrRotateV2Credentials(): ByteArray =
        credentialsStore.updateLocked { current, save ->
            if (current == null) {
                return@updateLocked generateDeviceCredentials().also { save(it) }
            }
            val check = runCatching { listTrustedPeers(current) }
            if (check.isSuccess) {
                return@updateLocked current.copyOf()
            }
            val err = check.exceptionOrNull()
            if (NetProtocolV2Ui.shouldRotateCredentialsOnError(err?.message, localProtoVersion)) {
                runCatching { File(applicationContext.filesDir, "p2p_peer_addr.txt").delete() }
                return@updateLocked generateDeviceCredentials().also { save(it) }
            }
            throw err ?: IllegalStateException("无法读取本地设备凭据")
        }

    private fun resetLegacyV1Credentials() {
        submitSafe(pairingExecutor) {
            val res = runCatching {
                val cleared = credentialsStore.clearIfLocked { current ->
                    if (current == null) return@clearIfLocked false
                    val check = runCatching { listTrustedPeers(current) }
                    if (check.isSuccess) return@clearIfLocked false
                    NetProtocolV2Ui.isLegacyCredentialsError(check.exceptionOrNull()?.message, localProtoVersion)
                }
                if (!cleared) return@runCatching false
                runCatching { File(applicationContext.filesDir, "p2p_peer_addr.txt").delete() }
                ImePrefs.activePeerSnapshot = null
                ImePrefs.lastPeerFailReason = ""
                ImePrefs.bumpP2pReloadSeq(applicationContext)
                true
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                res.onSuccess { didClear ->
                    refreshCollabSectionsAsync()
                    val msg = if (didClear) {
                        "已清理旧版凭据，请重新扫码配对或登录绑定 imehub 账号"
                    } else {
                        "当前未检测到可清理的旧版凭据"
                    }
                    Toast.makeText(this@SettingsActivity, msg, Toast.LENGTH_LONG).show()
                }.onFailure { err ->
                    Toast.makeText(this@SettingsActivity, "清理旧版凭据失败：${err.message}", Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun startPairingFlow(uri: String) {
        // Defense in depth: zero-packet protocol check for both QR scan return and pasted links.
        if (!validatePairingUriOrShowBlockedDialog(uri)) return

        val pairingCancelled = AtomicBoolean(false)
        activePairingCancelled?.set(true)
        activePairingCancelled = pairingCancelled
        activePairingCancelFn = null

        val connectingDlg = showSecureDialog(
            AlertDialog.Builder(this)
                .setTitle("正在连接电脑")
                .setMessage("正在执行 ML-KEM-1024 + ML-DSA-87 后量子握手（协议 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)}）…")
                .setCancelable(false)
                .setNegativeButton("取消") { _, _ -> pairingCancelled.set(true) }
                .create(),
        )

        submitSafe(pairingExecutor) {
            val connectResult = runCatching {
                val creds = loadOrRotateV2Credentials()
                try {
                    val deviceName = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
                    connectPairingQr(uri, creds, deviceName)
                } finally {
                    creds.fill(0)
                }
            }
            if (pairingCancelled.get()) {
                connectResult.onSuccess { pending -> runCatching { pending.cancel() } }
                runOnUiThread { dismissDialog(connectingDlg) }
                return@submitSafe
            }
            runOnUiThread {
                dismissDialog(connectingDlg)
                if (pairingCancelled.get() || isFinishing || isDestroyed) {
                    connectResult.onSuccess { pending ->
                        dispatchCancelSafe { pending.cancel() }
                    }
                    return@runOnUiThread
                }
                connectResult
                    .onSuccess { pending ->
                        activePairingCancelFn = { pending.cancel() }
                        val sasDlg = showSecureDialog(
                            AlertDialog.Builder(this)
                                .setTitle("核对 6 位安全比对码")
                                .setMessage(
                                    "安全比对码：${pending.sasCode()}\n\n" +
                                        "电脑地址：${pending.peerAddr()}\n" +
                                        "电脑指纹：${pending.peerFingerprintShort()}\n\n" +
                                        "请核对电脑屏幕上显示同一组 6 位数字，并在电脑点击「确认配对」。",
                                )
                                .setCancelable(false)
                                .setNegativeButton("取消配对") { _, _ ->
                                    pairingCancelled.set(true)
                                    activePairingCancelFn = null
                                    dispatchCancelSafe { pending.cancel() }
                                }
                                .create(),
                        )

                        submitSafe(pairingExecutor) {
                            val confirmResult = if (pairingCancelled.get()) {
                                runCatching { pending.cancel() }
                                Result.failure(IllegalStateException("用户已取消配对"))
                            } else {
                                runCatching {
                                    val outcome = pending.awaitConfirmation(45_000u)
                                    if (pairingCancelled.get()) {
                                        throw IllegalStateException("用户已取消配对")
                                    }
                                    val alreadyHubLinked: Boolean
                                    try {
                                        alreadyHubLinked = runCatching {
                                            isHubAccountLinked(outcome.updatedCredentialsJson)
                                        }.getOrDefault(false)
                                        credentialsStore.updateLocked { _, save ->
                                            save(outcome.updatedCredentialsJson)
                                            MdnsPeerDiscovery.writePeerAddrAtomically(applicationContext.filesDir, outcome.peerAddr)
                                        }
                                        ImePrefs.bumpP2pReloadSeq(applicationContext)
                                    } catch (saveErr: Throwable) {
                                        throw IllegalStateException("保存配对凭据失败：${saveErr.message}", saveErr)
                                    } finally {
                                        outcome.updatedCredentialsJson.fill(0)
                                    }
                                    outcome.peerDeviceName to alreadyHubLinked
                                }
                            }
                            runOnUiThread {
                                activePairingCancelFn = null
                                dismissDialog(sasDlg)
                                if (pairingCancelled.get() || isFinishing || isDestroyed) {
                                    return@runOnUiThread
                                }
                                confirmResult
                                    .onSuccess { (peerDeviceName, alreadyHubLinked) ->
                                        refreshCollabSectionsAsync()
                                        if (alreadyHubLinked) {
                                            Toast.makeText(this, "已成功配对：$peerDeviceName", Toast.LENGTH_LONG).show()
                                        } else {
                                            trackDialog(
                                                AlertDialog.Builder(this)
                                                    .setTitle("已配对：$peerDeviceName（局域网直连）")
                                                    .setMessage(
                                                        "当前为纯本地扫码配对，已可在同一局域网下加密协同，不会向云端上报此手机信息。\n\n" +
                                                            "如需在 5G/跨网使用云端密文中继或在 imehub 网页端查看此手机状态，可选择登录同一云账号。",
                                                    )
                                                    .setPositiveButton("登录云账号") { _, _ -> startHubLinkFlow() }
                                                    .setNegativeButton("仅局域网使用", null)
                                                    .show(),
                                            )
                                        }
                                    }
                                    .onFailure { err ->
                                        val classified = NetProtocolV2Ui.formatHubOrRelayErrorDialog(err.message, localProtoVersion)
                                        trackDialog(
                                            AlertDialog.Builder(this)
                                                .setTitle(if (classified.stopRetrying) classified.title else "配对未完成")
                                                .setMessage(
                                                    if (classified.stopRetrying) {
                                                        classified.message
                                                    } else {
                                                        err.message ?: "请检查电脑确认或重新扫码"
                                                    },
                                                )
                                                .setPositiveButton("确定", null)
                                                .show(),
                                        )
                                    }
                            }
                        }
                    }
                    .onFailure { err ->
                        val classified = NetProtocolV2Ui.formatHubOrRelayErrorDialog(err.message, localProtoVersion)
                        if (classified.stopRetrying) {
                            trackDialog(
                                AlertDialog.Builder(this)
                                    .setTitle(classified.title)
                                    .setMessage(classified.message)
                                    .setPositiveButton("确定", null)
                                    .show(),
                            )
                        } else {
                            val detail = err.message?.takeIf { it.isNotBlank() }?.let { "$it\n\n" }.orEmpty()
                            trackDialog(
                                AlertDialog.Builder(this)
                                    .setTitle("连接失败")
                                    .setMessage(
                                        "${detail}排查建议：\n" +
                                            "1. 确认电脑设置「多端协同与备份 → 手机协同」已开启监听；\n" +
                                            "2. 确认手机与电脑处于同一局域网网段（跨网请先绑定 imehub 账号）；\n" +
                                            "3. 若电脑刚升级版本，请确认 Windows 防火墙放行当前 MaNongImeHost。",
                                    )
                                    .setPositiveButton("确定", null)
                                    .show(),
                            )
                        }
                    }
            }
        }
    }

    private fun refreshCollabSectionsAsync() {
        if (!::peersContainer.isInitialized && !::hubContainer.isInitialized) return
        val seq = collabRefreshSeq.incrementAndGet()
        submitSafe(ioExecutor) {
            CnimeInputMethodService.drainHubUnauthorizedOnActiveService(applicationContext)
            val creds = runCatching { credentialsStore.load() }.getOrNull()
            val peers: List<TrustedPeerSummary>
            val hubLinked: Boolean
            val legacyCredentialsVersion: Int?
            val futureCredentialsVersion: Int?
            if (creds != null) {
                try {
                    val peersRes = runCatching { listTrustedPeers(creds) }
                    peers = peersRes.getOrDefault(emptyList())
                    val credCls = peersRes.exceptionOrNull()?.let {
                        NetProtocolV2Ui.classifyCredentialsError(it.message, localProtoVersion)
                    }
                    legacyCredentialsVersion = if (credCls?.status == NetProtocolV2Ui.CredentialsVersionStatus.LEGACY_TOO_OLD) {
                        credCls.foundVersion ?: 1
                    } else {
                        null
                    }
                    futureCredentialsVersion = if (credCls?.status == NetProtocolV2Ui.CredentialsVersionStatus.FUTURE_TOO_NEW) {
                        credCls.foundVersion ?: (localProtoVersion + 1)
                    } else {
                        null
                    }
                    hubLinked = if (legacyCredentialsVersion != null || futureCredentialsVersion != null) {
                        false
                    } else {
                        runCatching { isHubAccountLinked(creds) }.getOrDefault(false)
                    }
                } finally {
                    creds.fill(0)
                }
            } else {
                peers = emptyList()
                hubLinked = false
                legacyCredentialsVersion = null
                futureCredentialsVersion = null
            }
            val currentAddr = runCatching {
                val peerFile = File(applicationContext.filesDir, "p2p_peer_addr.txt")
                if (peerFile.isFile) peerFile.readText().trim() else ""
            }.getOrNull().orEmpty()
            val pendingLua = CnimeInputMethodService.peekPendingLuaFromActiveService()
            val lastFailReason = ImePrefs.lastPeerFailReason
            val snapshot = CollabSnapshot(
                peers = peers,
                currentAddr = currentAddr,
                hubLinked = hubLinked,
                pendingLua = pendingLua,
                legacyCredentialsVersion = legacyCredentialsVersion,
                futureCredentialsVersion = futureCredentialsVersion,
                lastFailReason = lastFailReason,
            )
            runOnUiThread {
                if (isFinishing || isDestroyed || collabRefreshSeq.get() != seq) return@runOnUiThread
                renderPairedPeers(
                    peers = snapshot.peers,
                    currentAddr = snapshot.currentAddr,
                    hubLinked = snapshot.hubLinked,
                    legacyCredentialsVersion = snapshot.legacyCredentialsVersion,
                    futureCredentialsVersion = snapshot.futureCredentialsVersion,
                )
                renderHubAndLuaSection(
                    hubLinked = snapshot.hubLinked,
                    pendingLua = snapshot.pendingLua,
                    hasAnyPeer = snapshot.peers.isNotEmpty(),
                    hasLocalQrPeers = snapshot.peers.any { !it.hubOnly },
                    lastFailReason = snapshot.lastFailReason,
                )
            }
        }
    }

    private fun openImeHubTopologyPage() {
        val parsed = runCatching { Uri.parse(IMEHUB_TOPOLOGY_URL) }.getOrNull()
        val safeHttps = parsed != null && parsed.scheme.equals("https", ignoreCase = true)
        if (!safeHttps) {
            Toast.makeText(this, "拓扑链接协议无效", Toast.LENGTH_SHORT).show()
            return
        }
        runCatching {
            startActivity(Intent(Intent.ACTION_VIEW, parsed))
        }.onFailure {
            Toast.makeText(this, "无法打开浏览器，请手动访问 $IMEHUB_TOPOLOGY_URL", Toast.LENGTH_LONG).show()
        }
    }

    private fun renderPairedPeers(
        peers: List<TrustedPeerSummary>,
        currentAddr: String,
        hubLinked: Boolean,
        legacyCredentialsVersion: Int?,
        futureCredentialsVersion: Int?,
    ) {
        if (!::peersContainer.isInitialized) return
        peersContainer.removeAllViews()

        val localOnly = ImePrefs.runModePref(this) == ImePrefs.RUN_MODE_LOCAL

        if (futureCredentialsVersion != null) {
            val futureCard = ui.card(
                fill = palette.warnBg,
                stroke = palette.warnBorder,
            )
            futureCard.addView(
                ui.cardHeader(
                    title = "检测到更新版本（v$futureCredentialsVersion）配对凭据",
                    trailingView = ui.badge(
                        "请升级手机端",
                        palette.cardBg,
                        palette.warnFg,
                        palette.warnBorder,
                    ),
                ),
            )
            futureCard.addView(
                ui.label(
                    "当前手机端网络协议为 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)}，检测到更高版本（v$futureCredentialsVersion）创建的本地设备凭据。为保护已有配对数据，未执行清理或覆盖；请将手机端码农输入法升级至最新版本。",
                    12.5f,
                    palette.inkSecondary,
                ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                ui.cardMarginParams(8f),
            )
            peersContainer.addView(futureCard)
            return
        }

        if (legacyCredentialsVersion != null) {
            val legacyCard = ui.card(
                fill = palette.warnBg,
                stroke = palette.warnBorder,
            )
            legacyCard.addView(
                ui.cardHeader(
                    title = "检测到旧版（v$legacyCredentialsVersion）配对凭据",
                    trailingView = ui.badge(
                        "需升级 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)}",
                        palette.cardBg,
                        palette.warnFg,
                        palette.warnBorder,
                        mono = true,
                    ),
                ),
            )
            legacyCard.addView(
                ui.label(
                    "当前已升级至纯血 ${NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion)} 网络协议，旧版（v$legacyCredentialsVersion）设备凭据与历史绑定已失效。请点击下方按钮重置旧凭据，然后重新扫码配对电脑或重新登录绑定 imehub 跨网账号。",
                    12.5f,
                    palette.inkSecondary,
                ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                ui.cardMarginParams(8f),
            )
            legacyCard.addView(
                ui.pillButton("重置旧凭据并准备重新配对", ButtonStyle.PRIMARY, compact = true) {
                    resetLegacyV1Credentials()
                },
                ui.cardMarginParams(10f),
            )
            peersContainer.addView(legacyCard)
            return
        }

        if (peers.isEmpty()) {
            val emptyCard = ui.card()
            if (hubLinked) {
                emptyCard.addView(
                    ui.cardHeader(
                        title = "已接入 imehub 跨网账号",
                        trailingView = ui.badge("等待桌面算力端", palette.okChipBg, palette.okFg, palette.okBorder),
                    ),
                )
                emptyCard.addView(
                    ui.label(
                        "当前尚未发现已绑定的 Windows / macOS 算力电脑。请在电脑端设置页点击「登录绑定 / 关联账号」，或点击下方打开网络拓扑排查。",
                        12.5f,
                        palette.inkMuted,
                    ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                    ui.cardMarginParams(8f),
                )
                emptyCard.addView(
                    ui.pillButton("打开网络拓扑与排障 (imehub)", ButtonStyle.SECONDARY, compact = true) {
                        openImeHubTopologyPage()
                    },
                    ui.cardMarginParams(10f),
                )
            } else {
                emptyCard.addView(
                    ui.cardHeader(
                        title = "本机独立运行中",
                        trailingView = ui.badge("零网络请求", palette.sunkenBg, palette.inkMuted, palette.stroke),
                    ),
                )
                emptyCard.addView(
                    ui.label(
                        "尚未绑定个人电脑。扫码配对（局域网直连）或登录绑定 imehub（支持跨网 IPv6 / 打洞 / 密文中继）后，即可借助电脑端神经模型加速长句重排，密码框物理断网。",
                        12.5f,
                        palette.inkMuted,
                    ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                    ui.cardMarginParams(8f),
                )
            }
            peersContainer.addView(emptyCard)
            return
        }

        val liveActive = if (localOnly) null else ImePrefs.activePeerSnapshot
        val peerModels = peers.map { peer ->
            CollabPeerPresentation.PeerItemModel(
                deviceIdHex = peer.deviceIdHex,
                deviceName = peer.deviceName,
                platform = peer.platform,
                fingerprintShort = peer.fingerprintShort,
                canServeCompute = peer.canServeCompute,
                hubOnly = peer.hubOnly,
            )
        }
        val partitioned = CollabPeerPresentation.partitionByRole(peerModels)
        var addedSections = 0

        if (partitioned.computeHosts.isEmpty()) {
            val noComputeCard = ui.card()
            noComputeCard.addView(
                ui.cardHeader(
                    title = "尚未发现算力电脑端",
                    trailingView = ui.badge("等待桌面算力端", palette.sunkenBg, palette.inkMuted, palette.stroke),
                ),
            )
            noComputeCard.addView(
                ui.label(
                    "同账号下仅检测到其他输入端设备，暂未发现可提供远程神经重排算力的 Windows / macOS 电脑。请在电脑端「多端协同与备份」扫码配对或登录同一 imehub 账号。",
                    12.5f,
                    palette.inkMuted,
                ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                ui.cardMarginParams(8f),
            )
            if (hubLinked) {
                noComputeCard.addView(
                    ui.pillButton("打开网络拓扑与排障 (imehub)", ButtonStyle.SECONDARY, compact = true) {
                        openImeHubTopologyPage()
                    },
                    ui.cardMarginParams(10f),
                )
            }
            peersContainer.addView(noComputeCard)
            addedSections++
        }

        partitioned.computeHosts.forEach { peer ->
            val activeLive = liveActive?.takeIf {
                CollabPeerPresentation.deviceIdsMatch(it.deviceIdHex, peer.deviceIdHex)
            }
            val isLive = activeLive != null
            val card = ui.card(
                fill = if (isLive) palette.okBg else palette.cardBg,
                stroke = if (isLive) palette.okBorder else palette.stroke,
            ).apply {
                alpha = if (localOnly) 0.65f else 1f
            }

            val headRow = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                val leftCol = LinearLayout(this@SettingsActivity).apply {
                    orientation = LinearLayout.VERTICAL
                    addView(
                        ui.label(peer.deviceName, 16f, palette.ink, bold = true).apply {
                            maxLines = 1
                            ellipsize = TextUtils.TruncateAt.END
                        },
                    )
                    addView(
                        ui.label("ML-KEM-1024 + ML-DSA-87 · ${peer.fingerprintShort}", 11f, palette.inkMuted, mono = true).apply {
                            maxLines = 1
                            ellipsize = TextUtils.TruncateAt.END
                        },
                        ui.cardMarginParams(2f),
                    )
                }
                addView(
                    leftCol,
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                        marginEnd = ui.dp(8f)
                    },
                )
                addView(
                    ui.badge(
                        NetProtocolV2Ui.formatProtocolVersionBadge(localProtoVersion),
                        palette.infoBg,
                        palette.infoFg,
                        palette.infoBorder,
                        mono = true,
                    ),
                    LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                        LinearLayout.LayoutParams.WRAP_CONTENT,
                    ).apply { marginEnd = ui.dp(6f) },
                )
                val statusBadge = when {
                    localOnly -> ui.badge("仅本机已暂停", palette.sunkenBg, palette.inkMuted, palette.stroke)
                    activeLive != null -> {
                        val ch = PeerChannelLabels.settingsChannelBadge(activeLive.channel)
                        ui.badge("● $ch · ${activeLive.rttMs} ms", palette.okChipBg, palette.okFg, palette.okBorder, mono = true)
                    }
                    else -> ui.badge(CollabPeerPresentation.peerRoleBadgeText(peer), palette.sunkenBg, palette.inkMuted, palette.stroke)
                }
                addView(statusBadge)
            }
            card.addView(headRow)

            if (activeLive != null) {
                val statsRow = LinearLayout(this).apply {
                    orientation = LinearLayout.HORIZONTAL
                    isBaselineAligned = false
                }
                fun metricBox(k: String, v: String, valueColor: Int = palette.ink): LinearLayout =
                    LinearLayout(this).apply {
                        orientation = LinearLayout.VERTICAL
                        setPadding(ui.dp(10f), ui.dp(8f), ui.dp(10f), ui.dp(8f))
                        background = ui.roundedBg(palette.cardBg, 10f)
                        addView(ui.label(k, 11f, palette.inkMuted))
                        addView(ui.label(v, 13f, valueColor, bold = true, mono = true), ui.cardMarginParams(3f))
                    }

                val modelText = if (activeLive.hasNeural) "${activeLive.inferBenchmarkMs} ms" else "基础模型"
                val powerText = if (activeLive.onAcPower) "插电满血" else "电池节能"
                val powerColor = if (activeLive.onAcPower) palette.okFg else palette.warnFg
                val tierText = PeerChannelLabels.settingsChannelTierLabel(activeLive.channel)
                statsRow.addView(
                    metricBox("神经重排", modelText),
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = ui.dp(6f) },
                )
                statsRow.addView(
                    metricBox("供电状态", powerText, powerColor),
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginEnd = ui.dp(6f) },
                )
                statsRow.addView(
                    metricBox("通道", tierText),
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f),
                )
                card.addView(statsRow, ui.cardMarginParams(10f))
            } else if (!localOnly && partitioned.computeHosts.size == 1 && !hubLinked && currentAddr.isNotEmpty()) {
                card.addView(
                    ui.label("最近局域网地址：$currentAddr", 11.5f, palette.inkMuted, mono = true),
                    ui.cardMarginParams(8f),
                )
            }

            val actionRow = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                if (CollabPeerPresentation.shouldShowReconnectButton(peer, localOnly, isLive)) {
                    addView(
                        ui.pillButton("立即重连", ButtonStyle.SECONDARY, compact = true) {
                            val triggered = CnimeInputMethodService.triggerForceReconnectOnActiveService()
                            Toast.makeText(
                                this@SettingsActivity,
                                if (triggered) "已发起连接探测…" else "请先切出码农输入法键盘后重连",
                                Toast.LENGTH_SHORT,
                            ).show()
                        },
                        LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                            marginEnd = ui.dp(8f)
                        },
                    )
                } else {
                    addView(
                        ui.label(
                            if (localOnly) "已切至仅本机模式" else "端到端后量子加密已就绪",
                            11.5f,
                            palette.inkMuted,
                        ),
                        LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                            marginEnd = ui.dp(8f)
                        },
                    )
                }
                addView(
                    ui.pillButton(CollabPeerPresentation.removeActionButtonLabel(peer), ButtonStyle.GHOST, compact = true) {
                        confirmRemoveTrustedPeer(peer, hubLinked)
                    },
                )
            }
            card.addView(actionRow, ui.cardMarginParams(10f))

            peersContainer.addView(card, ui.cardMarginParams(if (addedSections == 0) 0f else 10f))
            addedSections++
        }

        if (partitioned.otherInputDevices.isNotEmpty()) {
            val othersCard = ui.card(
                fill = palette.sunkenBg,
                stroke = palette.stroke,
            )
            othersCard.addView(
                ui.cardHeader(
                    title = "同账号其他输入端（${partitioned.otherInputDevices.size}）",
                    trailingView = ui.badge("仅输入端", palette.cardBg, palette.inkMuted, palette.stroke),
                ),
            )
            othersCard.addView(
                ui.label(
                    "以下设备不提供远程重排算力，无需手动重连；如需跨账号移除请前往 imehub 网页控制台。",
                    12f,
                    palette.inkMuted,
                ).apply { setLineSpacing(ui.dp(2f).toFloat(), 1f) },
                ui.cardMarginParams(6f),
            )

            partitioned.otherInputDevices.forEachIndexed { idx, inputPeer ->
                if (idx > 0) {
                    othersCard.addView(ui.divider(8f))
                }
                val row = LinearLayout(this).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    val infoCol = LinearLayout(this@SettingsActivity).apply {
                        orientation = LinearLayout.VERTICAL
                        addView(
                            ui.label("${inputPeer.deviceName} · ${inputPeer.platform}", 13.5f, palette.ink, bold = true).apply {
                                maxLines = 1
                                ellipsize = TextUtils.TruncateAt.END
                            },
                        )
                        addView(
                            ui.label("输入端 · ${inputPeer.fingerprintShort}", 11f, palette.inkMuted, mono = true).apply {
                                maxLines = 1
                                ellipsize = TextUtils.TruncateAt.END
                            },
                            ui.cardMarginParams(2f),
                        )
                    }
                    addView(
                        infoCol,
                        LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                            marginEnd = ui.dp(8f)
                        },
                    )
                    addView(
                        ui.pillButton(
                            CollabPeerPresentation.removeActionButtonLabel(inputPeer),
                            ButtonStyle.GHOST,
                            compact = true,
                        ) {
                            confirmRemoveTrustedPeer(inputPeer, hubLinked)
                        },
                    )
                }
                othersCard.addView(row, ui.cardMarginParams(if (idx == 0) 10f else 0f))
            }
            peersContainer.addView(othersCard, ui.cardMarginParams(if (addedSections == 0) 0f else 10f))
        }
    }

    private fun confirmRemoveTrustedPeer(peer: CollabPeerPresentation.PeerItemModel, hubLinked: Boolean) {
        val copy = CollabPeerPresentation.removePeerDialogCopy(peer, hubLinked)
        val builder = AlertDialog.Builder(this)
            .setTitle(copy.title)
            .setMessage(copy.message)
            .setPositiveButton(copy.confirmLabel) { _, _ ->
                submitSafe(pairingExecutor) {
                    val res = runCatching {
                        val removed = credentialsStore.updateLocked { latestCreds, save ->
                            if (latestCreds == null) return@updateLocked false
                            val updated = removeTrustedPeer(latestCreds, peer.deviceIdHex)
                            try {
                                save(updated)
                            } finally {
                                updated.fill(0)
                            }
                            // Always purge stale peer IP cache under storeLock so IME cannot keep probing a removed PC.
                            File(applicationContext.filesDir, "p2p_peer_addr.txt").delete()
                            true
                        }
                        if (removed) {
                            if (CollabPeerPresentation.deviceIdsMatch(ImePrefs.activePeerSnapshot?.deviceIdHex, peer.deviceIdHex)) {
                                ImePrefs.activePeerSnapshot = null
                            }
                            ImePrefs.bumpP2pReloadSeq(applicationContext)
                        }
                        removed
                    }
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        res.onSuccess { removed ->
                            if (removed) {
                                refreshCollabSectionsAsync()
                                Toast.makeText(
                                    this@SettingsActivity,
                                    if (peer.hubOnly) "已在本机停用该云端设备" else "已移除本地配对",
                                    Toast.LENGTH_SHORT,
                                ).show()
                            }
                        }.onFailure { err ->
                            Toast.makeText(this@SettingsActivity, "操作失败：${err.message}", Toast.LENGTH_LONG).show()
                        }
                    }
                }
            }
            .setNegativeButton("取消", null)
        if (copy.showManageCloudButton) {
            builder.setNeutralButton("打开 imehub 管理") { _, _ ->
                openImeHubTopologyPage()
            }
        }
        trackDialog(builder.show())
    }

    private fun renderHubAndLuaSection(
        hubLinked: Boolean,
        pendingLua: PendingLuaProposalFfi?,
        hasAnyPeer: Boolean,
        hasLocalQrPeers: Boolean,
        lastFailReason: String,
    ) {
        if (!::hubContainer.isInitialized) return
        hubContainer.removeAllViews()

        val localOnly = ImePrefs.runModePref(this) == ImePrefs.RUN_MODE_LOCAL
        val failBanner = if (!localOnly && ImePrefs.activePeerSnapshot == null) {
            NetProtocolV2Ui.describeFailReasonBanner(lastFailReason, localProtoVersion)
        } else {
            null
        }
        if (failBanner != null) {
            hubContainer.addView(
                ui.infoBanner(
                    title = failBanner.title,
                    body = failBanner.body,
                    bg = palette.warnBg,
                    border = palette.warnBorder,
                    fg = palette.warnFg,
                ),
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { bottomMargin = ui.dp(10f) },
            )
        }

        val hubRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val leftCol = LinearLayout(this@SettingsActivity).apply {
                orientation = LinearLayout.VERTICAL
                addView(ui.label("imehub 跨网账号", 14f, palette.ink, bold = true))
                addView(
                    ui.label(
                        if (hubLinked) "已绑定 · 支持 IPv6 直连、UDP 打洞与密文中继" else "未绑定 · 仅局域网直连",
                        12f,
                        if (hubLinked) palette.okFg else palette.inkMuted,
                    ),
                    ui.cardMarginParams(2f),
                )
            }
            addView(
                leftCol,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = ui.dp(8f)
                },
            )
            addView(
                ui.pillButton(if (hubLinked) "重新绑定" else "登录绑定", ButtonStyle.SECONDARY, compact = true) {
                    startHubLinkFlow()
                },
            )
        }
        hubContainer.addView(hubRow)

        if (hubLinked) {
            hubContainer.addView(
                ui.pillButton("打开网络拓扑与排障 (imehub)", ButtonStyle.PRIMARY, compact = true) {
                    openImeHubTopologyPage()
                },
                ui.cardMarginParams(10f),
            )
        }

        if (hubLinked || hasAnyPeer) {
            val extraRow = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                addView(
                    ui.pillButton("同步跨端词频 (CRDT)", ButtonStyle.SECONDARY, compact = true) {
                        runManualCrdtSync()
                    },
                    LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                        if (hubLinked) marginEnd = ui.dp(8f)
                    },
                )
                if (hubLinked) {
                    addView(
                        ui.pillButton("解绑云账号", ButtonStyle.GHOST, compact = true) {
                            confirmUnlinkHubAccount(hasLocalQrPeers)
                        },
                    )
                }
            }
            hubContainer.addView(extraRow, ui.cardMarginParams(8f))
        }

        if (pendingLua != null) {
            hubContainer.addView(ui.divider(10f))
            val luaBox = ui.infoBanner(
                title = "待审核 Lua 扩展脚本（未自动运行）",
                body = "来自「${pendingLua.fromDeviceName}」，需审阅源码并确认后才会加载。",
                bg = palette.warnBg,
                border = palette.warnBorder,
                fg = palette.warnFg,
            )
            luaBox.addView(
                ui.pillButton("查看并审核 Lua 脚本", ButtonStyle.PRIMARY, compact = true) {
                    showLuaReviewDialog(pendingLua)
                },
                ui.cardMarginParams(8f),
            )
            hubContainer.addView(luaBox)
        }
    }

    private fun openAuthUrlInCustomTab(parsed: Uri) {
        val intent = Intent(Intent.ACTION_VIEW, parsed).apply {
            val customTabsExtras = Bundle().apply {
                putBinder("android.support.customtabs.extra.SESSION", null)
            }
            putExtras(customTabsExtras)
            putExtra("android.support.customtabs.extra.TOOLBAR_COLOR", palette.cardBg)
            putExtra("android.support.customtabs.extra.TITLE_VISIBILITY", 1)
        }
        startActivity(intent)
    }

    private fun handleHubLinkedDeepLinkReturn() {
        val pollNow = activeHubPollTrigger
        if (pollNow != null) {
            Toast.makeText(this, "已返回码农输入法，正在完成云账号绑定…", Toast.LENGTH_SHORT).show()
            pollNow.invoke()
            return
        }
        refreshCollabSectionsAsync()
        if (ImePrefs.runModePref(this) != ImePrefs.RUN_MODE_LOCAL) {
            val probed = CnimeInputMethodService.triggerForceReconnectOnActiveService()
            Toast.makeText(
                this,
                if (probed) "已刷新云账号设备并开始探测算力端…" else "已刷新云账号绑定状态",
                Toast.LENGTH_SHORT,
            ).show()
        }
    }

    private fun confirmUnlinkHubAccount(hasLocalQrPeers: Boolean) {
        val copy = CollabPeerPresentation.unlinkHubDialogCopy(hasLocalQrPeers)
        trackDialog(
            AlertDialog.Builder(this)
                .setTitle(copy.title)
                .setMessage(copy.message)
                .setPositiveButton(copy.confirmLabel) { _, _ ->
                    submitSafe(pairingExecutor) {
                        val res = runCatching {
                            val unlinked = credentialsStore.updateLocked { latest, save ->
                                if (latest == null) return@updateLocked false
                                val updated = unlinkHubAccount(latest)
                                try {
                                    val hasRemainingPeers = runCatching { listTrustedPeers(updated).isNotEmpty() }.getOrDefault(false)
                                    save(updated)
                                    if (!hasRemainingPeers) {
                                        File(applicationContext.filesDir, "p2p_peer_addr.txt").delete()
                                    }
                                } finally {
                                    updated.fill(0)
                                }
                                true
                            }
                            if (unlinked) {
                                if (ImePrefs.activePeerSnapshot?.channel != "LAN") {
                                    ImePrefs.activePeerSnapshot = null
                                }
                                ImePrefs.bumpP2pReloadSeq(applicationContext)
                            }
                            unlinked
                        }
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            res.onSuccess { unlinked ->
                                if (unlinked) {
                                    refreshCollabSectionsAsync()
                                    Toast.makeText(this@SettingsActivity, "已解绑跨网账号", Toast.LENGTH_SHORT).show()
                                }
                            }.onFailure { err ->
                                Toast.makeText(this@SettingsActivity, "解绑失败：${err.message}", Toast.LENGTH_LONG).show()
                            }
                        }
                    }
                }
                .setNegativeButton("取消", null)
                .show(),
        )
    }

    private fun startHubLinkFlow() {
        val loadingDlg = showSecureDialog(
            AlertDialog.Builder(this)
                .setTitle("连接 imehub.socie.link")
                .setMessage("正在申请设备绑定授权码并执行 ML-DSA-87 持有证明…")
                .setCancelable(false)
                .create(),
        )

        submitSafe(pairingExecutor) {
            val initResult = runCatching {
                val creds = loadOrRotateV2Credentials()
                try {
                    val deviceName = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
                    startHubLink(creds, deviceName)
                } finally {
                    creds.fill(0)
                }
            }
            runOnUiThread {
                dismissDialog(loadingDlg)
                if (isFinishing || isDestroyed) return@runOnUiThread
                initResult
                    .onSuccess { pending ->
                        val userCode = pending.userCode()
                        val verifyUrl = pending.verifyUrl()
                        val cancelled = AtomicBoolean(false)
                        activeHubCancelled?.set(true)
                        activeHubCancelled = cancelled

                        val panel = LinearLayout(this).apply {
                            orientation = LinearLayout.VERTICAL
                            setPadding(ui.dp(20f), ui.dp(12f), ui.dp(20f), ui.dp(8f))
                            addView(ui.label("请在浏览器打开验证页面并输入下方授权码：", 13.5f, palette.ink))
                            addView(
                                TextView(this@SettingsActivity).apply {
                                    text = userCode
                                    typeface = Typeface.MONOSPACE
                                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 28f)
                                    setTextColor(palette.accent)
                                    gravity = Gravity.CENTER_HORIZONTAL
                                    setPadding(0, ui.dp(12f), 0, ui.dp(12f))
                                    setTextIsSelectable(true)
                                },
                            )
                            addView(ui.label("验证链接：$verifyUrl", 12f, palette.inkMuted, mono = true))
                            addView(
                                ui.pillButton("复制验证码并打开浏览器", ButtonStyle.PRIMARY, compact = true) {
                                    val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                    val sensitiveKey = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                                        ClipDescription.EXTRA_IS_SENSITIVE
                                    } else {
                                        EXTRA_IS_SENSITIVE_KEY
                                    }
                                    val clip = ClipData.newPlainText("imehub-code", userCode).apply {
                                        description.extras = PersistableBundle().apply {
                                            putBoolean(sensitiveKey, true)
                                        }
                                    }
                                    cm?.setPrimaryClip(clip)
                                    val parsed = runCatching { Uri.parse(verifyUrl) }.getOrNull()
                                    val safeScheme = parsed != null && (
                                        parsed.scheme.equals("https", ignoreCase = true) ||
                                            (parsed.scheme.equals("http", ignoreCase = true) &&
                                                (parsed.host == "127.0.0.1" || parsed.host == "localhost"))
                                        )
                                    if (!safeScheme) {
                                        Toast.makeText(this@SettingsActivity, "验证链接协议不安全，已阻止打开", Toast.LENGTH_LONG).show()
                                        return@pillButton
                                    }
                                    runCatching {
                                        openAuthUrlInCustomTab(parsed)
                                    }.onFailure {
                                        Toast.makeText(this@SettingsActivity, "已复制授权码：$userCode", Toast.LENGTH_SHORT).show()
                                    }
                                },
                                ui.cardMarginParams(12f),
                            )
                        }

                        var pendingPollRunnable: Runnable? = null
                        val stopHubPolling = {
                            cancelled.set(true)
                            pendingPollRunnable?.let { mainHandler.removeCallbacks(it) }
                            pendingPollRunnable = null
                            if (activeHubCancelled === cancelled) {
                                activeHubPollTrigger = null
                            }
                        }

                        val dlg = showSecureDialog(
                            AlertDialog.Builder(this)
                                .setTitle("登录绑定 imehub 跨网账号")
                                .setView(panel)
                                .setNegativeButton("取消") { _, _ -> stopHubPolling() }
                                .setOnDismissListener { stopHubPolling() }
                                .create(),
                        )

                        val deadlineMs = SystemClock.elapsedRealtime() + HUB_POLL_MAX_MS
                        var consecutiveFailures = 0
                        val pollInFlight = AtomicBoolean(false)
                        val repollRequested = AtomicBoolean(false)

                        fun schedulePoll(immediate: Boolean = false) {
                            if (cancelled.get() || isFinishing || isDestroyed || !dlg.isShowing) return
                            if (SystemClock.elapsedRealtime() >= deadlineMs) {
                                stopHubPolling()
                                dismissDialog(dlg)
                                Toast.makeText(this@SettingsActivity, "绑定授权超时，请重新发起绑定", Toast.LENGTH_LONG).show()
                                return
                            }
                            pendingPollRunnable?.let { mainHandler.removeCallbacks(it) }
                            pendingPollRunnable = null
                            if (!immediate) {
                                val r = Runnable {
                                    pendingPollRunnable = null
                                    schedulePoll(immediate = true)
                                }
                                pendingPollRunnable = r
                                mainHandler.postDelayed(r, 2_000L)
                                return
                            }
                            if (!pollInFlight.compareAndSet(false, true)) {
                                repollRequested.set(true)
                                return
                            }
                            repollRequested.set(false)
                            submitSafe(pairingExecutor) {
                                if (cancelled.get()) {
                                    pollInFlight.set(false)
                                    return@submitSafe
                                }
                                val outcome = runCatching {
                                    val polled = pending.pollOnce()
                                    if (polled is HubLinkPollOutcome.Linked) {
                                        try {
                                            if (!cancelled.get()) {
                                                credentialsStore.updateLocked { latestCreds, save ->
                                                    if (latestCreds != null) {
                                                        val merged = mergeLinkedCredentials(
                                                            latestCreds,
                                                            polled.updatedCredentialsJson,
                                                        )
                                                        try {
                                                            save(merged)
                                                        } finally {
                                                            merged.fill(0)
                                                        }
                                                    } else {
                                                        save(polled.updatedCredentialsJson)
                                                    }
                                                }
                                                ImePrefs.bumpP2pReloadSeq(applicationContext)
                                            }
                                        } finally {
                                            polled.updatedCredentialsJson.fill(0)
                                        }
                                    }
                                    polled
                                }
                                runOnUiThread {
                                    pollInFlight.set(false)
                                    if (cancelled.get() || isFinishing || isDestroyed) return@runOnUiThread
                                    outcome.onSuccess { res ->
                                        consecutiveFailures = 0
                                        when (res) {
                                            is HubLinkPollOutcome.Pending -> {
                                                val urgent = repollRequested.getAndSet(false)
                                                schedulePoll(immediate = urgent)
                                            }
                                            is HubLinkPollOutcome.Expired -> {
                                                stopHubPolling()
                                                dismissDialog(dlg)
                                                Toast.makeText(this@SettingsActivity, "绑定授权码已过期，请重试", Toast.LENGTH_LONG).show()
                                            }
                                            is HubLinkPollOutcome.Linked -> {
                                                stopHubPolling()
                                                dismissDialog(dlg)
                                                refreshCollabSectionsAsync()
                                                if (ImePrefs.runModePref(this@SettingsActivity) != ImePrefs.RUN_MODE_LOCAL) {
                                                    CnimeInputMethodService.triggerForceReconnectOnActiveService()
                                                }
                                                Toast.makeText(
                                                    this@SettingsActivity,
                                                    "已绑定跨网账号，发现 ${res.peerCount} 台同账号设备，正在自动探测算力端…",
                                                    Toast.LENGTH_LONG,
                                                ).show()
                                            }
                                        }
                                    }.onFailure { err ->
                                        val classified = NetProtocolV2Ui.formatHubOrRelayErrorDialog(err.message, localProtoVersion)
                                        if (classified.stopRetrying) {
                                            stopHubPolling()
                                            dismissDialog(dlg)
                                            trackDialog(
                                                AlertDialog.Builder(this@SettingsActivity)
                                                    .setTitle(classified.title)
                                                    .setMessage(classified.message)
                                                    .setPositiveButton("确定", null)
                                                    .show(),
                                            )
                                            return@onFailure
                                        }
                                        consecutiveFailures++
                                        if (consecutiveFailures >= HUB_POLL_MAX_CONSECUTIVE_FAILURES) {
                                            stopHubPolling()
                                            dismissDialog(dlg)
                                            Toast.makeText(
                                                this@SettingsActivity,
                                                "绑定状态轮询连续失败：${err.message ?: "请检查网络连接"}",
                                                Toast.LENGTH_LONG,
                                            ).show()
                                        } else {
                                            val retry = Runnable {
                                                pendingPollRunnable = null
                                                schedulePoll(immediate = true)
                                            }
                                            pendingPollRunnable = retry
                                            mainHandler.postDelayed(retry, 3_000L)
                                        }
                                    }
                                }
                            }
                        }
                        activeHubPollTrigger = {
                            mainHandler.post { schedulePoll(immediate = true) }
                        }
                        val firstPoll = Runnable {
                            pendingPollRunnable = null
                            schedulePoll(immediate = true)
                        }
                        pendingPollRunnable = firstPoll
                        mainHandler.postDelayed(firstPoll, 1_500L)
                    }
                    .onFailure { err ->
                        val classified = NetProtocolV2Ui.formatHubOrRelayErrorDialog(err.message, localProtoVersion)
                        trackDialog(
                            AlertDialog.Builder(this)
                                .setTitle(if (classified.stopRetrying) classified.title else "无法发起跨网绑定")
                                .setMessage(
                                    if (classified.stopRetrying) {
                                        classified.message
                                    } else {
                                        err.message ?: "请检查网络连接后重试"
                                    },
                                )
                                .setPositiveButton("确定", null)
                                .show(),
                        )
                    }
            }
        }
    }

    private fun runManualCrdtSync() {
        if (ImePrefs.runModePref(this) == ImePrefs.RUN_MODE_LOCAL) {
            Toast.makeText(this, "当前处于「仅本机离线」模式，无法同步；请先切换为协同模式。", Toast.LENGTH_LONG).show()
            return
        }
        Toast.makeText(this, "正在连接电脑同步跨端词频…", Toast.LENGTH_SHORT).show()
        submitSafe(pairingExecutor) {
            val learningOn = ImePrefs.learning(applicationContext)
            var syncedChannel: String? = null
            val activeRes = CnimeInputMethodService.syncUserDataNowOnActiveService()
            if (activeRes != null) {
                syncedChannel = ImePrefs.activePeerSnapshot?.channel
            }
            val result = activeRes ?: runCatching {
                val creds = credentialsStore.load() ?: error("尚未生成设备凭据")
                try {
                    val udStore = KeystoreUserDataStore(applicationContext)
                    val existingUd = udStore.load()
                    val peerFile = File(filesDir, "p2p_peer_addr.txt")
                    val addr = if (peerFile.isFile) peerFile.readText().trim() else ""
                    val tmp = MobileImeSession(RunMode.SMART_COLLABORATIVE)
                    try {
                        tmp.setSyncWatermarksPath(
                            File(applicationContext.filesDir, CrdtV3SyncCommitHelper.SYNC_WATERMARKS_V2_FILE).absolutePath,
                        )
                        if (existingUd != null) tmp.loadUserDataBytes(existingUd)
                        tmp.setLearningEnabled(learningOn)
                        runCatching {
                            val ifaces = LocalNetworkInterfaceCollector.collectFromConnectivityManager(applicationContext)
                            tmp.updateLocalNetworkInterfaces(ifaces)
                        }
                        tmp.configureP2pPeer(creds, addr)
                        var persistedPostSync = false
                        val changed = CrdtV3SyncCommitHelper.runWithCrashSafePersistence(
                            hasDirty = { tmp.hasDirtyUserData() },
                            exportSnapshot = {
                                val snap = tmp.exportUserDataSnapshot()
                                snap.seq to snap.bytes
                            },
                            saveEncryptedSnapshot = { bytes ->
                                udStore.save(bytes)
                                persistedPostSync = true
                            },
                            markSaved = { seq ->
                                tmp.markUserDataSaved(seq)
                            },
                            runSync = {
                                val res = tmp.syncUserDataNow()
                                syncedChannel = runCatching { tmp.activePeerInfo()?.channel }.getOrNull()
                                res
                            },
                            didSyncChange = { it },
                        )
                        if (persistedPostSync) {
                            ImePrefs.bumpUserDataReloadSeq(applicationContext)
                        }
                        tmp.sleepP2p()
                        changed
                    } finally {
                        if (!CnimeInputMethodService.persistHubUnauthorizedIfNeeded(applicationContext, credentialsStore, tmp)) {
                            CnimeInputMethodService.persistHubCredentialsUpdateIfNeeded(credentialsStore, tmp)
                        }
                        runCatching { tmp.close() }
                    }
                } finally {
                    creds.fill(0)
                }
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                result
                    .onSuccess { changed ->
                        refreshCollabSectionsAsync()
                        val msg = when {
                            PeerChannelLabels.isRelay(syncedChannel) ->
                                if (changed) "已通过加密中继完成跨端词频同步（已合并更新）" else "已通过加密中继完成跨端词频同步（已是最新）"
                            PeerChannelLabels.isDirectChannel(syncedChannel) ->
                                if (changed) "已通过直连完成跨端词频同步（已合并更新）" else "已通过直连完成跨端词频同步（已是最新）"
                            else ->
                                if (changed) "跨端词频 CRDT 同步成功（已合并更新）" else "跨端词频同步完成（已是最新）"
                        }
                        Toast.makeText(
                            this,
                            msg,
                            Toast.LENGTH_LONG,
                        ).show()
                    }
                    .onFailure { err ->
                        refreshCollabSectionsAsync()
                        val classified = NetProtocolV2Ui.formatHubOrRelayErrorDialog(err.message, localProtoVersion)
                        if (classified.stopRetrying) {
                            trackDialog(
                                AlertDialog.Builder(this)
                                    .setTitle(classified.title)
                                    .setMessage(classified.message)
                                    .setPositiveButton("确定", null)
                                    .show(),
                            )
                        } else {
                            Toast.makeText(this, "跨端同步失败：${err.message}", Toast.LENGTH_LONG).show()
                        }
                    }
            }
        }
    }

    private fun showLuaReviewDialog(proposal: PendingLuaProposalFfi) {
        val bodyView = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(ui.dp(20f), ui.dp(10f), ui.dp(20f), ui.dp(8f))
            addView(ui.label("来源设备：${proposal.fromDeviceName}", 14f, palette.ink, bold = true))
            addView(
                ui.label("SHA-384：${proposal.sha384Hex}", 11f, palette.inkMuted, mono = true).apply {
                    setTextIsSelectable(true)
                },
                ui.cardMarginParams(4f),
            )
            addView(
                ui.label("为保障安全，来自对端设备的 Lua 扩展必须由您完整审阅确认后才会加载：", 12f, palette.inkSecondary),
                ui.cardMarginParams(6f),
            )
            addView(
                ScrollView(this@SettingsActivity).apply {
                    background = ui.roundedBg(palette.sunkenBg, 10f, palette.stroke, 1f)
                    addView(
                        ui.label(proposal.script, 12f, palette.ink, mono = true).apply {
                            setTextIsSelectable(true)
                            setPadding(ui.dp(10f), ui.dp(8f), ui.dp(10f), ui.dp(8f))
                        },
                    )
                },
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    ui.dp(220f),
                ).apply { topMargin = ui.dp(8f) },
            )
        }
        trackDialog(
            AlertDialog.Builder(this)
                .setTitle("审核来自电脑的 Lua 脚本")
                .setView(bodyView)
                .setPositiveButton("信任并启用") { _, _ ->
                    submitSafe(pairingExecutor) {
                        val res = CnimeInputMethodService.respondPendingLuaOnActiveService(
                            applicationContext,
                            true,
                            proposal.sha384Hex,
                        )
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            refreshCollabSectionsAsync()
                            res.onSuccess { applied ->
                                Toast.makeText(
                                    this,
                                    if (applied != null) "已启用来自「${proposal.fromDeviceName}」的 Lua 规则" else "待审核脚本已变化或失效，未启用",
                                    Toast.LENGTH_LONG,
                                ).show()
                            }.onFailure { err ->
                                Toast.makeText(this, "启用 Lua 脚本失败：${err.message}", Toast.LENGTH_LONG).show()
                            }
                        }
                    }
                }
                .setNegativeButton("拒绝丢弃") { _, _ ->
                    submitSafe(pairingExecutor) {
                        CnimeInputMethodService.respondPendingLuaOnActiveService(
                            applicationContext,
                            false,
                            proposal.sha384Hex,
                        )
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            refreshCollabSectionsAsync()
                            Toast.makeText(this, "已拒绝该 Lua 脚本", Toast.LENGTH_SHORT).show()
                        }
                    }
                }
                .show(),
        )
    }

    companion object {
        private const val EXTRA_IS_SENSITIVE_KEY = "android.content.extra.IS_SENSITIVE"
        private const val TAB_APPEARANCE = 0
        private const val TAB_TYPING = 1
        private const val TAB_LEXICON = 2
        internal const val TAB_COLLAB = 3

        private const val STATE_ACTIVE_TAB = "cnime_settings_active_tab"
        private const val STATE_AWAITING_ENABLE = "cnime_onboarding_awaiting_enable"
        private const val STATE_PENDING_PICKER = "cnime_onboarding_pending_picker"
        private const val STATE_MISTAP_HINT = "cnime_onboarding_mistap_hint"
        private const val AUTO_PICKER_DELAY_MS = 150L
        private const val POST_PICKER_REFRESH_DELAY_MS = 220L
        internal const val EXTRA_ACTIVE_TAB = "cnime_settings_extra_tab"
        private const val IMEHUB_TOPOLOGY_URL = "https://imehub.socie.link/devices"

        private const val REQ_QR_SCAN = 702
        private const val REQ_EXPORT_BACKUP = 703
        private const val REQ_IMPORT_BACKUP = 704
        private const val HUB_POLL_MAX_MS = 10 * 60 * 1000L
        private const val HUB_POLL_MAX_CONSECUTIVE_FAILURES = 5
    }
}
