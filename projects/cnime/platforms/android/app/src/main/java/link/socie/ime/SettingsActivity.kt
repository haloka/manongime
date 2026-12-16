package link.socie.ime

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import link.socie.ime.p2p.MdnsPeerDiscovery
import link.socie.ime.security.KeystoreCredentialsStore
import link.socie.ime.security.KeystoreUserDataStore
import link.socie.ime.security.RustlsInit
import link.socie.ime.ui.Skins
import uniffi.ime_ffi.HubLinkPollOutcome
import uniffi.ime_ffi.MobileImeSession
import uniffi.ime_ffi.PendingLuaProposalFfi
import uniffi.ime_ffi.RunMode
import uniffi.ime_ffi.connectPairingQr
import uniffi.ime_ffi.generateDeviceCredentials
import uniffi.ime_ffi.isHubAccountLinked
import uniffi.ime_ffi.listTrustedPeers
import uniffi.ime_ffi.removeTrustedPeer
import uniffi.ime_ffi.startHubLink
import uniffi.ime_ffi.unlinkHubAccount

/** Launcher entry and the keyboard's 设置 button: enable/switch the keyboard, skin, light/dark, haptics. */
class SettingsActivity : Activity() {

    private val pairingExecutor = Executors.newSingleThreadExecutor()
    private val cancelExecutor = Executors.newSingleThreadExecutor()
    private val mainHandler = Handler(Looper.getMainLooper())
    private var activeHubCancelled: AtomicBoolean? = null
    private var activePairingCancelled: AtomicBoolean? = null
    private var activePairingCancelFn: (() -> Unit)? = null
    private val openDialogs = ArrayList<AlertDialog>()
    private lateinit var credentialsStore: KeystoreCredentialsStore
    private lateinit var hubContainer: LinearLayout
    private lateinit var peersContainer: LinearLayout

    private fun trackDialog(dlg: AlertDialog): AlertDialog {
        openDialogs.removeAll { !it.isShowing }
        openDialogs.add(dlg)
        return dlg
    }

    private fun dismissDialog(dlg: AlertDialog) {
        openDialogs.remove(dlg)
        runCatching { dlg.dismiss() }
    }

    private fun dp(v: Float) = (v * resources.displayMetrics.density + 0.5f).toInt()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        RustlsInit.ensureInitialized(this)
        credentialsStore = KeystoreCredentialsStore(applicationContext)
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20f), dp(24f), dp(20f), dp(24f))
        }

        column.addView(text(getString(R.string.app_name), 22f))
        column.addView(text("先在系统设置里启用这个输入法，再在任意输入框里切换过来。", 14f, top = 8f))
        column.addView(
            Button(this).apply {
                text = "打开系统输入法设置"
                setOnClickListener { startActivity(Intent(Settings.ACTION_INPUT_METHOD_SETTINGS)) }
            },
        )
        column.addView(
            Button(this).apply {
                text = "切换输入法"
                setOnClickListener {
                    (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showInputMethodPicker()
                }
            },
        )

        column.addView(text("试一试", 17f, top = 24f))
        column.addView(text("点下面的框调出键盘；不同的框会换成对应的键盘。", 13f))
        val landscape = resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
        column.addView(
            Button(this).apply {
                text = if (landscape) "回到竖屏" else "横屏试打"
                // Only this page turns; the system's auto-rotate setting is left alone. Back means
                // portrait outright: with rotation locked, UNSPECIFIED kept the page in landscape.
                setOnClickListener {
                    requestedOrientation = if (landscape) {
                        ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                    } else {
                        ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                    }
                }
            },
        )
        column.addView(field("普通文字", InputType.TYPE_CLASS_TEXT))
        column.addView(
            field(
                "多行文字（回车换行；英文句首自动大写）",
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES,
                lines = 3,
            ),
        )
        column.addView(field("密码", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD))
        column.addView(field("数字", InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL))
        column.addView(field("网址", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI))

        column.addView(text("中文键盘布局", 17f, top = 24f))
        val zhLayouts = RadioGroup(this)
        listOf("26 键全拼", "9 宫格拼音").forEachIndexed { i, name ->
            zhLayouts.addView(RadioButton(this).apply {
                id = ZH_LAYOUT_ID_BASE + i
                text = name
            })
        }
        zhLayouts.check(ZH_LAYOUT_ID_BASE + ImePrefs.zhLayout(this))
        zhLayouts.setOnCheckedChangeListener { _, id ->
            ImePrefs.setZhLayout(this, (id - ZH_LAYOUT_ID_BASE).coerceIn(0, 1))
        }
        column.addView(zhLayouts)

        column.addView(text("皮肤", 17f, top = 24f))
        val skins = RadioGroup(this)
        Skins.NAMES.forEachIndexed { i, name ->
            skins.addView(RadioButton(this).apply {
                id = SKIN_ID_BASE + i
                text = name
            })
        }
        skins.check(SKIN_ID_BASE + ImePrefs.skin(this))
        skins.setOnCheckedChangeListener { _, id -> ImePrefs.setSkin(this, id - SKIN_ID_BASE) }
        column.addView(skins)

        column.addView(text("深浅色", 17f, top = 24f))
        val modes = RadioGroup(this)
        listOf("跟随系统", "浅色", "深色").forEachIndexed { i, name ->
            modes.addView(RadioButton(this).apply {
                id = THEME_ID_BASE + i
                text = name
            })
        }
        modes.check(THEME_ID_BASE + ImePrefs.themeMode(this))
        modes.setOnCheckedChangeListener { _, id -> ImePrefs.setThemeMode(this, id - THEME_ID_BASE) }
        column.addView(modes)

        @Suppress("DEPRECATION")
        column.addView(
            Switch(this).apply {
                text = "按键震动"
                isChecked = ImePrefs.haptics(this@SettingsActivity)
                setOnCheckedChangeListener { _, on -> ImePrefs.setHaptics(this@SettingsActivity, on) }
                setPadding(0, dp(24f), 0, 0)
            },
        )
        @Suppress("DEPRECATION")
        column.addView(
            Switch(this).apply {
                text = "打拼音出表情和符号（xiaolian → 😊，jiantou → →）"
                isChecked = ImePrefs.pinyinSymbols(this@SettingsActivity)
                setOnCheckedChangeListener { _, on -> ImePrefs.setPinyinSymbols(this@SettingsActivity, on) }
                setPadding(0, dp(16f), 0, 0)
            },
        )

        column.addView(text("个人词库与自学习", 17f, top = 24f))
        @Suppress("DEPRECATION")
        column.addView(
            Switch(this).apply {
                text = "个人词频与自造词学习（密码框自动停用，本机硬件密钥加密）"
                isChecked = ImePrefs.learning(this@SettingsActivity)
                setOnCheckedChangeListener { _, on -> ImePrefs.setLearning(this@SettingsActivity, on) }
                setPadding(0, dp(8f), 0, dp(8f))
            },
        )
        @Suppress("DEPRECATION")
        column.addView(
            Switch(this).apply {
                text = "选词后下一词联想（端侧零拷贝召回 + PC 神经协同）"
                isChecked = ImePrefs.nextWord(this@SettingsActivity)
                setOnCheckedChangeListener { _, on -> ImePrefs.setNextWord(this@SettingsActivity, on) }
                setPadding(0, dp(4f), 0, dp(8f))
            },
        )
        column.addView(
            Button(this).apply {
                text = "清空个人学习数据"
                setOnClickListener {
                    trackDialog(
                        AlertDialog.Builder(this@SettingsActivity)
                            .setTitle("清空个人学习数据")
                            .setMessage("确定清空所有已学习的词频、上下文偏好与自造词记录吗？此操作不可撤销。")
                            .setPositiveButton("清空") { _, _ ->
                                pairingExecutor.execute {
                                    val learningOn = ImePrefs.learning(applicationContext)
                                        val activeRes = CnimeInputMethodService.clearUserDataOnActiveService()
                                        val finalRes = activeRes ?: runCatching {
                                            val store = KeystoreUserDataStore(applicationContext)
                                            val existing = store.load()
                                            val tmp = MobileImeSession(RunMode.LOCAL_ONLY)
                                            try {
                                                if (existing != null) tmp.loadUserDataBytes(existing)
                                                tmp.clearUserData()
                                                tmp.setLearningEnabled(learningOn)
                                                store.save(tmp.exportUserDataSnapshot().bytes)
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
            },
        )

        column.addView(text("多端算力协同（后量子 P2P）", 17f, top = 24f))
        column.addView(text("运行模式：协同模式在同局域网连接个人电脑加速重排，密码框物理断网。", 13f))
        val runModes = RadioGroup(this)
        listOf(
            "自动推荐（按本机内存与微基准）",
            "智能协同（默认）",
            "仅本机离线（关闭 P2P 网络）",
            "PC 极客模式（顶栏展示 ⚡PC 与实时延迟）",
        ).forEachIndexed { i, label ->
            runModes.addView(RadioButton(this).apply {
                id = RUN_MODE_ID_BASE + i
                text = label
            })
        }
        runModes.check(RUN_MODE_ID_BASE + ImePrefs.runModePref(this).coerceIn(0, 3))
        runModes.setOnCheckedChangeListener { _, id ->
            ImePrefs.setRunModePref(this, (id - RUN_MODE_ID_BASE).coerceIn(0, 3))
        }
        column.addView(runModes)

        @Suppress("DEPRECATION")
        column.addView(
            Switch(this).apply {
                text = "跨端剪贴板同步（默认关闭 · 仅已配对设备，PC 推送仅入加密历史与顶栏胶囊，不覆盖手机系统剪贴板）"
                isChecked = ImePrefs.clipboardSync(this@SettingsActivity)
                setOnCheckedChangeListener { _, on -> ImePrefs.setClipboardSync(this@SettingsActivity, on) }
                setPadding(0, dp(10f), 0, dp(10f))
            },
        )

        column.addView(
            Button(this).apply {
                text = "扫码配对电脑"
                @Suppress("DEPRECATION")
                setOnClickListener {
                    startActivityForResult(Intent(this@SettingsActivity, QrScanActivity::class.java), REQ_QR_SCAN)
                }
            },
        )
        column.addView(
            Button(this).apply {
                text = "粘贴 / 输入配对链接"
                setOnClickListener { showManualPairingDialog() }
            },
        )
        column.addView(text("跨网协同账号与词频同步（imehub.socie.link）", 15f, top = 12f))
        hubContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(hubContainer)
        refreshHubAndLuaSection()

        column.addView(text("已绑定电脑", 15f, top = 12f))
        peersContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        column.addView(peersContainer)
        refreshPairedPeers()

        val bundle = runCatching {
            assets.open("lexicon/bundle_id.txt").bufferedReader().use { it.readText().trim() }
        }.getOrNull()
        column.addView(text("词库数据：" + (bundle ?: "没有打包，只能用内置的几十个词"), 13f, top = 24f))
        column.addView(
            text(
                "表情来自 Unicode emoji 15.1，中文名称和关键词来自 Unicode CLDR 45（Unicode 许可）；" +
                    "带调读音来自 pinyin-data（MIT 许可）。许可全文在安装包的 assets/licenses 里。",
                12f,
                top = 8f,
            ),
        )

        setContentView(
            ScrollView(this).apply {
                fitsSystemWindows = true
                addView(column)
            },
        )
    }

    override fun onResume() {
        super.onResume()
        refreshHubAndLuaSection()
        refreshPairedPeers()
    }

    override fun onDestroy() {
        activeHubCancelled?.set(true)
        activePairingCancelled?.set(true)
        activePairingCancelFn?.let { cancelFn ->
            runCatching { cancelExecutor.execute { runCatching { cancelFn() } } }
        }
        activePairingCancelFn = null
        for (dlg in openDialogs.toList()) {
            runCatching { dlg.dismiss() }
        }
        openDialogs.clear()
        mainHandler.removeCallbacksAndMessages(null)
        pairingExecutor.shutdownNow()
        cancelExecutor.shutdown()
        super.onDestroy()
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_QR_SCAN && resultCode == RESULT_OK) {
            val uri = data?.getStringExtra(QrScanActivity.EXTRA_PAIRING_URI)?.trim().orEmpty()
            if (uri.isNotEmpty()) startPairingFlow(uri)
        }
    }

    private fun showManualPairingDialog() {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val clipText = runCatching {
            cm?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString()?.trim()
        }.getOrNull().orEmpty()
        val input = EditText(this).apply {
            hint = "cnime://pair?v=2&..."
            if (clipText.startsWith("cnime://pair?")) setText(clipText)
        }
        trackDialog(
            AlertDialog.Builder(this)
                .setTitle("粘贴电脑配对链接")
                .setMessage("在电脑设置「关于 → 配对新手机」点击「复制配对链接」后粘贴到此处：")
                .setView(input)
                .setPositiveButton("开始配对") { _, _ ->
                    val uri = input.text.toString().trim()
                    if (uri.startsWith("cnime://pair?")) {
                        startPairingFlow(uri)
                    } else {
                        Toast.makeText(this, "无效的 cnime://pair 链接", Toast.LENGTH_SHORT).show()
                    }
                }
                .setNegativeButton("取消", null)
                .show(),
        )
    }

    private fun startPairingFlow(uri: String) {
        val pairingCancelled = AtomicBoolean(false)
        activePairingCancelled?.set(true)
        activePairingCancelled = pairingCancelled
        activePairingCancelFn = null

        val connectingDlg = trackDialog(
            AlertDialog.Builder(this)
                .setTitle("正在连接电脑")
                .setMessage("正在执行 ML-KEM-1024 + ML-DSA-87 后量子握手…")
                .setCancelable(false)
                .setNegativeButton("取消") { _, _ -> pairingCancelled.set(true) }
                .show(),
        )

        pairingExecutor.execute {
            val connectResult = runCatching {
                val existing = credentialsStore.load()
                val creds = existing ?: generateDeviceCredentials().also { credentialsStore.save(it) }
                val deviceName = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
                connectPairingQr(uri, creds, deviceName)
            }
            runOnUiThread {
                dismissDialog(connectingDlg)
                if (pairingCancelled.get() || isFinishing || isDestroyed) {
                    connectResult.onSuccess { pending ->
                        runCatching { cancelExecutor.execute { runCatching { pending.cancel() } } }
                    }
                    return@runOnUiThread
                }
                connectResult
                    .onSuccess { pending ->
                        activePairingCancelFn = { pending.cancel() }
                        val sasDlg = trackDialog(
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
                                    // Must run off pairingExecutor because awaitConfirmation is currently blocking it.
                                    runCatching { cancelExecutor.execute { runCatching { pending.cancel() } } }
                                }
                                .show(),
                        )

                        pairingExecutor.execute {
                            val confirmResult = if (pairingCancelled.get()) {
                                runCatching { pending.cancel() }
                                Result.failure(IllegalStateException("用户已取消配对"))
                            } else {
                                runCatching { pending.awaitConfirmation(45_000u) }
                            }
                            runOnUiThread {
                                activePairingCancelFn = null
                                dismissDialog(sasDlg)
                                if (pairingCancelled.get() || isFinishing || isDestroyed) {
                                    // Never persist credentials after the user cancelled SAS confirmation.
                                    return@runOnUiThread
                                }
                                confirmResult
                                    .onSuccess { outcome ->
                                        runCatching {
                                            credentialsStore.save(outcome.updatedCredentialsJson)
                                            MdnsPeerDiscovery.writePeerAddrAtomically(applicationContext.filesDir, outcome.peerAddr)
                                            ImePrefs.bumpP2pReloadSeq(this)
                                        }.onSuccess {
                                            refreshHubAndLuaSection()
                                            refreshPairedPeers()
                                            Toast.makeText(this, "已成功配对：${outcome.peerDeviceName}", Toast.LENGTH_LONG).show()
                                        }.onFailure { err ->
                                            Toast.makeText(this, "保存配对凭据失败：${err.message}", Toast.LENGTH_LONG).show()
                                        }
                                    }
                                    .onFailure { err ->
                                        trackDialog(
                                            AlertDialog.Builder(this)
                                                .setTitle("配对未完成")
                                                .setMessage(err.message ?: "请检查电脑确认或重新扫码")
                                                .setPositiveButton("确定", null)
                                                .show(),
                                        )
                                    }
                            }
                        }
                    }
                    .onFailure { err ->
                        trackDialog(
                            AlertDialog.Builder(this)
                                .setTitle("连接失败")
                                .setMessage(err.message ?: "无法连接电脑端，请确认在同一局域网并开启了手机协同")
                                .setPositiveButton("确定", null)
                                .show(),
                        )
                    }
            }
        }
    }

    private fun refreshPairedPeers() {
        if (!::peersContainer.isInitialized) return
        peersContainer.removeAllViews()
        val creds = runCatching { credentialsStore.load() }.getOrNull()
        val peers = if (creds != null) runCatching { listTrustedPeers(creds) }.getOrDefault(emptyList()) else emptyList()
        if (peers.isEmpty()) {
            peersContainer.addView(text("暂无已绑定电脑（纯本机运行，零网络请求）", 13f, top = 4f))
            return
        }
        val currentAddr = runCatching { File(filesDir, "p2p_peer_addr.txt").readText().trim() }.getOrNull().orEmpty()
        val liveActive = ImePrefs.activePeerSnapshot
        for (peer in peers) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(0, dp(6f), 0, dp(6f))
                addView(text("${peer.deviceName}  (${peer.platform} · ${peer.fingerprintShort})", 14f))
                if (liveActive != null && liveActive.deviceIdHex.equals(peer.deviceIdHex, ignoreCase = true)) {
                    val ch = when (liveActive.channel) {
                        "LAN" -> "局域网"
                        "IPv6" -> "IPv6 直连"
                        else -> "UDP 打洞"
                    }
                    val power = if (liveActive.onAcPower) "插电" else "电池"
                    val model = if (liveActive.hasNeural) "神经重排 ${liveActive.inferBenchmarkMs}ms" else "基础模型"
                    addView(text("● 当前活跃 · $ch · RTT ${liveActive.rttMs}ms · $model · $power", 12f))
                }
                if (currentAddr.isNotEmpty()) addView(text("最近地址：$currentAddr", 12f))
                addView(
                    Button(this@SettingsActivity).apply {
                        text = "解除绑定"
                        setOnClickListener {
                            trackDialog(
                                AlertDialog.Builder(this@SettingsActivity)
                                    .setTitle("解除绑定")
                                    .setMessage("确定移除「${peer.deviceName}」的信任公钥吗？")
                                    .setPositiveButton("移除") { _, _ ->
                                        val targetDeviceId = peer.deviceIdHex
                                        pairingExecutor.execute {
                                            val res = runCatching {
                                                val latestCreds = credentialsStore.load() ?: return@runCatching false
                                                val updated = removeTrustedPeer(latestCreds, targetDeviceId)
                                                credentialsStore.save(updated)
                                                if (listTrustedPeers(updated).isEmpty()) {
                                                    File(filesDir, "p2p_peer_addr.txt").delete()
                                                }
                                                ImePrefs.bumpP2pReloadSeq(applicationContext)
                                                true
                                            }
                                            runOnUiThread {
                                                if (isFinishing || isDestroyed) return@runOnUiThread
                                                res.onSuccess { removed ->
                                                    if (removed) {
                                                        refreshHubAndLuaSection()
                                                        refreshPairedPeers()
                                                        Toast.makeText(this@SettingsActivity, "已解除绑定", Toast.LENGTH_SHORT).show()
                                                    }
                                                }.onFailure { err ->
                                                    Toast.makeText(this@SettingsActivity, "解除绑定失败：${err.message}", Toast.LENGTH_SHORT).show()
                                                }
                                            }
                                        }
                                    }
                                    .setNegativeButton("取消", null)
                                    .show(),
                            )
                        }
                    },
                )
            }
            peersContainer.addView(row)
        }
    }

    private fun refreshHubAndLuaSection() {
        if (!::hubContainer.isInitialized) return
        hubContainer.removeAllViews()
        val creds = runCatching { credentialsStore.load() }.getOrNull()
        val hubLinked = creds != null && isHubAccountLinked(creds)
        val hasTrustedPeers = creds != null && runCatching { listTrustedPeers(creds).isNotEmpty() }.getOrDefault(false)

        hubContainer.addView(
            text(
                if (hubLinked) {
                    "账号状态：已绑定 imehub.socie.link 跨网账号（支持 IPv6 直连与 UDP 打洞）"
                } else {
                    "账号状态：未绑定跨网账号（仅局域网直连）"
                },
                13f,
                top = 4f,
            ),
        )
        hubContainer.addView(
            Button(this).apply {
                text = if (hubLinked) "重新绑定 imehub 跨网账号" else "登录 imehub 绑定跨网账号"
                setOnClickListener { startHubLinkFlow() }
            },
        )
        if (hubLinked || hasTrustedPeers) {
            hubContainer.addView(
                Button(this).apply {
                    text = "立即同步跨端词频（CRDT）"
                    setOnClickListener { runManualCrdtSync() }
                },
            )
        }
        if (hubLinked) {
            hubContainer.addView(
                Button(this).apply {
                    text = "解绑跨网账号"
                    setOnClickListener {
                        trackDialog(
                            AlertDialog.Builder(this@SettingsActivity)
                                .setTitle("解绑跨网账号")
                                .setMessage("解绑后将停用跨网 IPv6/打洞连接与跨网心跳，已本地配对的局域网设备仍可保留。确定解绑吗？")
                                .setPositiveButton("解绑") { _, _ ->
                                    pairingExecutor.execute {
                                        val res = runCatching {
                                            val latest = credentialsStore.load() ?: return@runCatching false
                                            val updated = unlinkHubAccount(latest)
                                            credentialsStore.save(updated)
                                            ImePrefs.bumpP2pReloadSeq(applicationContext)
                                            true
                                        }
                                        runOnUiThread {
                                            if (isFinishing || isDestroyed) return@runOnUiThread
                                            res.onSuccess { unlinked ->
                                                if (unlinked) {
                                                    refreshHubAndLuaSection()
                                                    refreshPairedPeers()
                                                    Toast.makeText(this@SettingsActivity, "已解绑跨网账号", Toast.LENGTH_SHORT).show()
                                                }
                                            }.onFailure { err ->
                                                Toast.makeText(this@SettingsActivity, "解绑失败：${err.message}", Toast.LENGTH_SHORT).show()
                                            }
                                        }
                                    }
                                }
                                .setNegativeButton("取消", null)
                                .show(),
                        )
                    }
                },
            )
        }

        val pendingLua = CnimeInputMethodService.peekPendingLuaFromActiveService()
        if (pendingLua != null) {
            hubContainer.addView(
                text(
                    "收到来自「${pendingLua.fromDeviceName}」的 Lua 扩展脚本待审核（未自动运行）",
                    13f,
                    top = 8f,
                ),
            )
            hubContainer.addView(
                Button(this).apply {
                    text = "查看并审核 Lua 脚本"
                    setOnClickListener { showLuaReviewDialog(pendingLua) }
                },
            )
        }
    }

    private fun startHubLinkFlow() {
        val loadingDlg = trackDialog(
            AlertDialog.Builder(this)
                .setTitle("连接 imehub.socie.link")
                .setMessage("正在申请设备绑定授权码并执行 ML-DSA-87 持有证明…")
                .setCancelable(false)
                .show(),
        )

        pairingExecutor.execute {
            val initResult = runCatching {
                val existing = credentialsStore.load()
                val creds = existing ?: generateDeviceCredentials().also { credentialsStore.save(it) }
                val deviceName = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
                startHubLink(creds, deviceName)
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
                            setPadding(dp(20f), dp(12f), dp(20f), dp(8f))
                            addView(text("请在浏览器打开验证页面并输入下方授权码：", 14f))
                            addView(
                                TextView(this@SettingsActivity).apply {
                                    text = userCode
                                    typeface = Typeface.MONOSPACE
                                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 28f)
                                    gravity = Gravity.CENTER_HORIZONTAL
                                    setPadding(0, dp(12f), 0, dp(12f))
                                    setTextIsSelectable(true)
                                },
                            )
                            addView(text("验证链接：$verifyUrl", 12f))
                            addView(
                                Button(this@SettingsActivity).apply {
                                    text = "复制验证码并打开浏览器"
                                    setOnClickListener {
                                        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                        cm?.setPrimaryClip(ClipData.newPlainText("imehub-code", userCode))
                                        val parsed = runCatching { Uri.parse(verifyUrl) }.getOrNull()
                                        val safeScheme = parsed != null && (
                                            parsed.scheme.equals("https", ignoreCase = true) ||
                                                (parsed.scheme.equals("http", ignoreCase = true) &&
                                                    (parsed.host == "127.0.0.1" || parsed.host == "localhost"))
                                            )
                                        if (!safeScheme) {
                                            Toast.makeText(this@SettingsActivity, "验证链接协议不安全，已阻止打开", Toast.LENGTH_LONG).show()
                                            return@setOnClickListener
                                        }
                                        runCatching {
                                            startActivity(Intent(Intent.ACTION_VIEW, parsed))
                                        }.onFailure {
                                            Toast.makeText(this@SettingsActivity, "已复制授权码：$userCode", Toast.LENGTH_SHORT).show()
                                        }
                                    }
                                },
                            )
                        }

                        val dlg = trackDialog(
                            AlertDialog.Builder(this)
                                .setTitle("登录绑定 imehub 跨网账号")
                                .setView(panel)
                                .setNegativeButton("取消") { _, _ -> cancelled.set(true) }
                                .setOnDismissListener { cancelled.set(true) }
                                .show(),
                        )

                        val deadlineMs = SystemClock.elapsedRealtime() + HUB_POLL_MAX_MS
                        var consecutiveFailures = 0

                        fun schedulePoll() {
                            if (cancelled.get() || isFinishing || isDestroyed || !dlg.isShowing) return
                            if (SystemClock.elapsedRealtime() >= deadlineMs) {
                                cancelled.set(true)
                                dismissDialog(dlg)
                                Toast.makeText(this@SettingsActivity, "绑定授权超时，请重新发起绑定", Toast.LENGTH_LONG).show()
                                return
                            }
                            pairingExecutor.execute {
                                if (cancelled.get()) return@execute
                                val outcome = runCatching { pending.pollOnce() }
                                runOnUiThread {
                                    if (cancelled.get() || isFinishing || isDestroyed) return@runOnUiThread
                                    outcome.onSuccess { res ->
                                        consecutiveFailures = 0
                                        when (res) {
                                            is HubLinkPollOutcome.Pending -> {
                                                mainHandler.postDelayed({ schedulePoll() }, 2_000L)
                                            }
                                            is HubLinkPollOutcome.Expired -> {
                                                cancelled.set(true)
                                                dismissDialog(dlg)
                                                Toast.makeText(this@SettingsActivity, "绑定授权码已过期，请重试", Toast.LENGTH_LONG).show()
                                            }
                                            is HubLinkPollOutcome.Linked -> {
                                                cancelled.set(true)
                                                dismissDialog(dlg)
                                                runCatching {
                                                    credentialsStore.save(res.updatedCredentialsJson)
                                                    ImePrefs.bumpP2pReloadSeq(this@SettingsActivity)
                                                }.onSuccess {
                                                    refreshHubAndLuaSection()
                                                    refreshPairedPeers()
                                                    Toast.makeText(
                                                        this@SettingsActivity,
                                                        "已绑定跨网账号，发现 ${res.peerCount} 台同账号设备",
                                                        Toast.LENGTH_LONG,
                                                    ).show()
                                                }.onFailure { err ->
                                                    Toast.makeText(this@SettingsActivity, "保存凭据失败：${err.message}", Toast.LENGTH_LONG).show()
                                                }
                                            }
                                        }
                                    }.onFailure { err ->
                                        consecutiveFailures++
                                        if (consecutiveFailures >= HUB_POLL_MAX_CONSECUTIVE_FAILURES) {
                                            cancelled.set(true)
                                            dismissDialog(dlg)
                                            Toast.makeText(
                                                this@SettingsActivity,
                                                "绑定状态轮询连续失败：${err.message ?: "请检查网络连接"}",
                                                Toast.LENGTH_LONG,
                                            ).show()
                                        } else {
                                            mainHandler.postDelayed({ schedulePoll() }, 3_000L)
                                        }
                                    }
                                }
                            }
                        }
                        mainHandler.postDelayed({ schedulePoll() }, 1_500L)
                    }
                    .onFailure { err ->
                        trackDialog(
                            AlertDialog.Builder(this)
                                .setTitle("无法发起跨网绑定")
                                .setMessage(err.message ?: "请检查网络连接后重试")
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
        pairingExecutor.execute {
            val learningOn = ImePrefs.learning(applicationContext)
            val activeRes = CnimeInputMethodService.syncUserDataNowOnActiveService()
            val result = activeRes ?: runCatching {
                val creds = credentialsStore.load() ?: error("尚未生成设备凭据")
                val udStore = KeystoreUserDataStore(applicationContext)
                val existingUd = udStore.load()
                val peerFile = File(filesDir, "p2p_peer_addr.txt")
                val addr = if (peerFile.isFile) peerFile.readText().trim() else ""
                val tmp = MobileImeSession(RunMode.SMART_COLLABORATIVE)
                try {
                    if (existingUd != null) tmp.loadUserDataBytes(existingUd)
                    tmp.setLearningEnabled(learningOn)
                    tmp.configureP2pPeer(creds, addr)
                    val changed = tmp.syncUserDataNow()
                    if (changed || tmp.hasDirtyUserData()) {
                        udStore.save(tmp.exportUserDataSnapshot().bytes)
                        ImePrefs.bumpUserDataReloadSeq(applicationContext)
                    }
                    tmp.sleepP2p()
                    changed
                } finally {
                    runCatching { tmp.close() }
                }
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                result
                    .onSuccess { changed ->
                        refreshHubAndLuaSection()
                        Toast.makeText(
                            this,
                            if (changed) "跨端词频 CRDT 同步成功（已合并更新）" else "跨端词频同步完成（已是最新）",
                            Toast.LENGTH_LONG,
                        ).show()
                    }
                    .onFailure { err ->
                        Toast.makeText(this, "跨端同步失败：${err.message}", Toast.LENGTH_LONG).show()
                    }
            }
        }
    }

    private fun showLuaReviewDialog(proposal: PendingLuaProposalFfi) {
        val bodyView = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20f), dp(10f), dp(20f), dp(8f))
            addView(text("来源设备：${proposal.fromDeviceName}", 14f))
            addView(
                TextView(this@SettingsActivity).apply {
                    text = "SHA-384：${proposal.sha384Hex}"
                    typeface = Typeface.MONOSPACE
                    setTextSize(TypedValue.COMPLEX_UNIT_DIP, 11f)
                    setTextIsSelectable(true)
                    setPadding(0, dp(2f), 0, dp(4f))
                },
            )
            addView(text("为保障安全，来自对端设备的 Lua 扩展必须由您完整审阅确认后才会加载：", 12f, top = 4f))
            addView(
                ScrollView(this@SettingsActivity).apply {
                    addView(
                        TextView(this@SettingsActivity).apply {
                            text = proposal.script
                            typeface = Typeface.MONOSPACE
                            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 12f)
                            setTextIsSelectable(true)
                            setPadding(dp(6f), dp(8f), dp(6f), dp(8f))
                        },
                    )
                },
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    dp(220f),
                ),
            )
        }
        trackDialog(
            AlertDialog.Builder(this)
                .setTitle("审核来自电脑的 Lua 脚本")
                .setView(bodyView)
                .setPositiveButton("信任并启用") { _, _ ->
                    pairingExecutor.execute {
                        val res = CnimeInputMethodService.respondPendingLuaOnActiveService(
                            applicationContext,
                            true,
                            proposal.sha384Hex,
                        )
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            refreshHubAndLuaSection()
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
                    pairingExecutor.execute {
                        CnimeInputMethodService.respondPendingLuaOnActiveService(
                            applicationContext,
                            false,
                            proposal.sha384Hex,
                        )
                        runOnUiThread {
                            if (isFinishing || isDestroyed) return@runOnUiThread
                            refreshHubAndLuaSection()
                            Toast.makeText(this, "已拒绝该 Lua 脚本", Toast.LENGTH_SHORT).show()
                        }
                    }
                }
                .show(),
        )
    }

    /** A try-out field. No setSingleLine(): it would swap out the password field's masking. */
    private fun field(hint: String, type: Int, lines: Int = 1) = EditText(this).apply {
        this.hint = hint
        inputType = type
        if (lines > 1) {
            minLines = lines
            gravity = Gravity.TOP or Gravity.START
        }
    }

    private fun text(value: String, sizeDp: Float, top: Float = 0f) = TextView(this).apply {
        text = value
        setTextSize(TypedValue.COMPLEX_UNIT_DIP, sizeDp)
        setPadding(0, dp(top), 0, dp(4f))
    }

    companion object {
        private const val ZH_LAYOUT_ID_BASE = 50
        private const val SKIN_ID_BASE = 100
        private const val THEME_ID_BASE = 200
        private const val RUN_MODE_ID_BASE = 300
        private const val REQ_QR_SCAN = 702
        private const val HUB_POLL_MAX_MS = 10 * 60 * 1000L
        private const val HUB_POLL_MAX_CONSECUTIVE_FAILURES = 5
    }
}
