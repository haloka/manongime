# MaNongIme Android 软键盘客户端

> **一级支持（目标系统 Android 16，兼容 Android 9+ / API 28+，支持 16 KB 页大小）**：已纳入 GitHub Actions 自动 CI 与 Release 自动构建打包（`arm64` APK）。本输入法只做全拼与九宫格 T9（不做双拼、五笔）；APK 内置与桌面同源的完整 `system.lexicon` 与 `lattice-lm.bin`（3-gram 词转移模型），纯离线即可顺畅输入；为省体积和省电默认不含 ONNX 神经重排模型，**配对电脑端后可借用电脑端 29.5M 神经重排算力进一步提升长句准确度并同步词频**。

## 设计要点
- **纯 CE 存储（无 Direct Boot）**：`AndroidManifest.xml` 里输入法服务和设置页都声明 `android:directBootAware="false"`，并关掉了 `allowBackup`。
  - 会变的数据都在默认的凭据加密（CE）区：P2P 设备凭据用 Android Keystore 里不可导出的 `AES-256-GCM` 密钥加密后存在 `filesDir/p2p_credentials_pqc.bin`，对端地址也在那里；个人词频与自造词学习（`ime-user-data`）同样经 Keystore 硬件主密钥加密存于 `filesDir/user-data.enc`（`KeystoreUserDataStore`，支持设置页开关与一键清空）；键盘偏好（皮肤、最近使用、收藏、肤色、个性化学习开关等）在 SharedPreferences `cnime_prefs`。
  - 不变的数据跟着 APK：词库和语言模型从 APK 原地映射（见「词库」），Lua 规则以 `ime-lua` 默认规则内置编入 `libcnime_ffi.so`；通过 P2P 对端推送的新 Lua 脚本（`sync.lua.propose.v1`）不会静默生效，必须经设置页人工审核确认后才写入 `filesDir/user_rules.lua` 并重载。
  - 个人词频与自造词学习：`ime-ffi` 通过独立的 `RwLock` 接入 `ime-user-data`（`CNIMEUD1` v4，支持按设备派生 8B `node_id` 的 `G-Counter`、`clear_epoch` 与跨端确定性合并；按 `unix_seconds / 86_400` 天桶与桌面共享半衰期口径），支持选词频次提权、上下文偏好与分段选词自造词；`onFinishInputView` / 5 秒防抖后台加密写盘，且在联网协同时按至少 120 秒节流后台增量同步至电脑端。
- **隐私分流**：只有 `TYPE_TEXT_VARIATION_PASSWORD`、`VISIBLE_PASSWORD`、`WEB_PASSWORD` 和 `TYPE_NUMBER_VARIATION_PASSWORD` 物理断网（`security/InputPrivacyClassifier.kt`）并完全停用个人学习（零内存更新、零落盘）；浏览器无痕模式按常规输入处理。
- **Rust + Lua 核心**：通过 `core/crates/ime-ffi`（`UniFFI`）连接；`ime-engine` 关掉了默认的 `ort` feature，手机上不带 ONNX Runtime，但 `Lexicon` 已通过 `set_word_transition_model` 挂载桌面同源 `HybridLanguageModel`（3-gram 词转移模型），并在 `onTrimMemory` 时调用 `MobileImeSession.trimMemory()` 释放惰性缓存。内存口径与实测见「词库」一节。

## 键盘界面

按设计稿实现，尺寸按 411 dp 宽的手机 1:1 换算（顶栏 52 dp + 键区 224 dp，密码框多一排数字）。

- `ui/KeyboardTheme.kt`：五套皮肤（奶油宇宙、素色、霜蓝、墨白、软糖手绘），每套分浅色和深色；前四套颜色与电脑版 `ime-preferences-windows/src/skins.rs` 一致，第五套「软糖手绘」面向移动端提供白底手绘描边、四角鹅卵石圆角与马卡龙功能键分色。
- `ui/Layouts.kt`：中文 26 键、中文九宫格（T9，含左栏 `64dp` 可滚动标点/锁定音节列表）、英文、数字符号、符号与表情面板（见下节）、数字键盘、密码框（强制回退 26 键布局）、光标编辑等布局。
- `ui/KeyboardView.kt`：键盘自己绘制，支持键盘三档高度调节（紧凑 / 标准 / 舒适）、可选按键点击音效、主副字号标注（T9 `2 ABC` 等）与不滚动主区邻键容差滑动，处理以下手势：
  - 按下时放大预览，长按输入角标、弹出标点或带调字母，符号长按出菜单。
  - 删除长按连删，左滑清空拼音；选词误上屏后按单次退格支持一键撤回并恢复原拼音/T9 组合态（密码框停用）。
  - 英文模式支持双击空格自动输入句号「`. `」（单次退格可还原）。
  - 展开候选/符号/剪贴板/编辑面板时按系统返回键优先退回主键盘。
  - 空格左右滑动移动光标。
  - 符号面板的格子上下滚动（可甩动），分节标题，分区列表单独滚动。
- `ui/TopBar.kt`：顶栏，有以下几种状态：
  - 工具条（含「简 / 繁」OpenCC 繁简一键切换、「9键 / 26」中文布局一键切换与「，。」中英文标点开关）
  - 拼音 + 协同状态胶囊（本机 / PC 协同 · 延迟 / 超时）+ 候选，电脑推荐的候选标 PC
  - 候选展开时的表头（含「注音」开关）
  - 密码框的“隐私本地 · 已物理断网”
  - 符号面板的分类标签（表情用图标，最右是 🔍 搜索；符号类最右是 ☰ 全部分类）
  - 全部分区的码位栏：码位、字、名称、插入
  - 表情搜索：拼音 +「搜索表情」+ 找到的表情
- `ui/CandidatePanel.kt`：候选展开；开「注音」时每个候选下面优先展示 Rust 解码器返回的词级带调拼音（`FfiCandidate.pinyin`，按字配对回退 `PinyinTones`），长按候选出菜单。
- `ui/PopupOverlay.kt`：按键气泡、长按选项、长按菜单（滑到某项松手执行；不滑就松手，菜单留着等点）。默认处于 `LAYER_TYPE_NONE` 不常驻离屏位图，仅在气泡/菜单可见绘制阴影时临时开启 `LAYER_TYPE_SOFTWARE`。
- `SettingsActivity`：桌面入口兼设置页（按 Paper & Ink 浅色 / Graphite 深色双套令牌设计，支持「跟随系统 / 浅色 / 深色」即时切换、Android 15 边到边与横屏刘海延展安全避让、自适应熊猫桌面图标与 Android 13 单色主题图标）。
  - **顶部固定导航**：熊猫图标品牌栏 + `>_ 试打` 底部抽屉入口 + 4 分段页签（`外观` | `输入` | `词库` | `协同`），彻底告别超长纵向表单。
  - **外观**：可折叠就绪/两步引导状态条、5 套皮肤可视化色卡（软糖手绘/奶油宇宙大卡 + 素色/霜蓝/墨白紧凑三联卡）、中文布局（26 键 / 9 宫格）、三档键盘高度、深浅外观与震动/音效开关。
  - **输入**：`OpenCC S2T` 繁体输出（学习与协同仍归并简体，顶栏「简/繁」胶囊随时快切）、输入框内联拼音预览（`setComposingText`）、打拼音出表情符号、桌面同源声/韵母模糊音（含动态开启组数徽标）、单次退格撤回与英文双击空格句号。
  - **词库**：本地自定义快捷短语（`3 / 200`、圆角新增/编辑弹窗，密码框自动停用且绝不上传电脑重排）、`Keystore` 硬件加密个人词频与下一词联想（含清空确认）、以及系统 `SAF` 零权限 JSON 配置导出与导入（显式排除 P2P 私钥、剪贴板历史与加密学习库）。
  - **协同**：已配对电脑实时遥测卡（延迟、神经重排耗时、供电状态、QUIC 0-RTT、一键 CRDT 同步与解绑）、扫码配对（Camera2 ~720p 灰度取景框 + 纯 Rust `rqrr` 零 Google Play 依赖，支持一键切回粘贴链接）、6 位安全比对码（SAS）核对、`imehub.socie.link` 跨网账号绑定与解绑（`rustls-platform-verifier` + ML-DSA-87 PoP + 3 路 Happy Eyeballs 建连与 NAT 打洞）、运行模式切换、默认关闭的跨端剪贴板同步、Lua 扩展脚本非静默人工审核弹窗，以及词库版本与开源许可说明。
  - **键盘试打演练场（`>_ 试打` 底部抽屉）**：支持普通、多行、密码（自动展示绿色 `SAFE-001` 物理隐私保护横幅）、数字、网址 5 种输入框按需切换并自动唤起对应键盘；横屏时自动切为紧凑单行顶栏布局防止输入框被键盘遮挡，并提供「横屏试打 / 回到竖屏」一键切换。
- 细节：
  - **中文九宫格（T9）与后台异步解码**：无论 26 键或 9 宫格，Rust 解码均在后台 `decodeExecutor` 按最新 `decodeInputSeq` 防抖执行，选词提交前通过 `ensureLatestDecodedSync()` 屏障同步等待最新解码完成；9 宫格模式下输入数字时左栏展示 Rust `T9SidebarItem` 候选音节列表供点选锁定（并可用顶键或退格回退），同时主区按键点击支持邻键防误触容差。
  - 中文模式下，第三排长按出全角标点，其中 v 是成对的引号；打开「,.」标点开关后改出半角。
  - 英文按输入框的要求在句首自动大写。
  - 全角标点按字形水平居中。
  - 键上的字超宽时自动缩小。
  - 符号格子右侧有滚动条。
- 横屏（`setCompact`）：
  - 顶栏把拼音、候选、状态排成一行，高 40 dp；键高乘 0.75，排距 6 dp；整个键盘约 208 dp，约占屏高一半。
  - 符号面板加列：表情 16 列、颜文字 6 列、符号 12 列；候选展开按宽度分 4～10 列。
  - 2026-12-04 在 SH-51C 横屏实测：各面板、密码框、数字框、边缘气泡都正常。
  - 设置页的“横屏试打”只请求设置页自己的方向，不动自动旋转开关；“回到竖屏”直接请求竖屏。
  - 在 SH-51C 上，锁定方向时，设置页横着的这段时间里系统的 `user_rotation` 会变成 1，回到竖屏后恢复为 0。

## 符号与表情

按设计稿「符号与表情」页实现（2026-12-04）。

- **面板**：底栏是「返回 · 表情｜颜文字｜符号 · 删除」，顶栏是当前大类的分类。各分类连续滚动，点分类跳过去，滚动时分类跟着高亮。再次打开回到上次的大类和分类。
  - 表情：最近 + Unicode 的 9 个分组，每行 8 个；带肤色的长按选 6 种肤色，记住每个表情上次选的。
  - 表情搜索：表情顶栏右边的 🔍。打拼音，候选栏列出找到的表情（最多 48 个），点了上屏后可以接着搜，按「符号」回表情页。
    - 查找顺序：先找和前 5 个候选词相同的 CLDR 关键词，再查手写对照表，然后是以候选词开头的关键词（xin → 新郎、新闻……），最后是以所打字母开头的对照表条目（xiao → xiaolian、xiaoku）。
  - 颜文字：8 类约 120 条，每行 3 个，太长的自动缩小；用过的进「最近」。
  - 符号：15 类（`SymbolData.kt`），「常用」里先列收藏和最近；「拼音」类每行是原字母加四声，可切大写。☰ 打开全部分类。
  - 全部分区：左边是 28 个 Unicode 区块，右边是该区块里手机能显示的字，点一下直接插入，同时在顶栏显示码位和名称（CLDR 有中文名就用中文，否则用 Unicode 英文名）。点「码位」可输十六进制码位插入。
  - 符号长按：显示码位和名称，可收藏、复制。
- **打拼音出表情和符号**：在前两个候选之后插最多 5 个，不发给电脑重排。来源有两个：
  - 手写的对照表（jiantou → → ⇒，pingfang → ²，yanwenzi → 颜文字）。
  - CLDR 中文关键词，只取表情（笑脸 → 😀 😃 😁）。
  - 设置页可关。
- **标点开关**：工具条「，。」切成「,.」后，中文键盘的逗号、句号、第三排角标和长按标点都出半角。开关状态会记住；符号面板的「中文」类照样出全角。
- **英文长按带调字母**：a e i o u v c n s y z 长按出 ā á ǎ à ä 等，第一个仍是原来的角标。
- **候选注音**：
  - 候选展开的表头点「注音」，每个候选下面标带调拼音，开关会记住。优先使用词库解码器随候选返回的逐词读音（`FfiCandidate.pinyin`），缺失时再按输入音节从单字表回退匹配（如“重”打 zhong 出 zhòng、打 chong 出 chóng）。
  - 在候选展开里长按候选，可以上屏汉字、带调拼音或注音符号，也可以复制拼音；顶栏那一行候选不支持长按。
  - 若读音需回退至单字表时，同一音节不同声调的多音字（种 zhǒng/zhòng）取第一个读音。
- **数据**：由 `tools/gen_symbol_assets.py` 生成，放在 `app/src/main/assets/`。
  - `emoji/emoji.txt`：Unicode emoji 15.1 的 emoji-test.txt，1898 个，36 KB。
  - `emoji/keywords.txt`、`emoji/names.txt`：Unicode CLDR 45 的中文关键词和名称（Unicode License v3），72 KB 和 34 KB。
  - `pinyin/readings.txt`：mozillazg/pinyin-data 的带调读音（MIT），26,712 字，294 KB。
  - 许可全文在 `assets/licenses/`：emoji-test.txt 和 CLDR 同属 Unicode License v3，见 `cldr-LICENSE.txt`；pinyin-data 见 `pinyin-data-LICENSE.txt`。
  - 生成结果已放进 `assets/`，构建时不会重新生成。要更新时，先把脚本开头列的源文件下载到同一目录，再运行 `python -I tools/gen_symbol_assets.py <下载目录> app/src/main/assets`。
- **表情字体**：SH-51C 上系统的 COLRv1 彩色表情字体只画出一部分（😃 只有眼睛和嘴）。设置页的输入框和系统设置的搜索框里都是这样，应该是系统级的问题。键盘里改用系统同时自带的位图字体 `NotoColorEmojiLegacy.ttf` 来画（`ui/EmojiFont.kt`）。
- **按需拆分加载（`EmojiData.kt`）**：`EmojiData` 已拆为打字期轻量可绘制索引（`preloadForTyping` / `ensureDrawableIndex`）与面板 UI 分组/名称表（`groups` / `nameTable` 仅在首次打开表情面板或长按查字名时才解析）。
- **实测**（SH-51C，Batch 1A 拆分前）：打开面板时构建布局，符号约 25 ms、表情约 41 ms、颜文字约 15 ms。内存见「词库」一节。
- **没做**（2026-12-04 决定先不做）：
  - 按词取读音（phrase-pinyin-data）。
  - 颜文字只有约 120 条，设计稿写的是 300 条左右。

## 词库

- **来源**：APK 里带的是电脑版的同一份 `system.lexicon` 和 `model-runtime/lattice-lm.bin`，来自 `config/build-assets.lock.json` 锁定的数据包。
- **构建**：
  - 构建时 `prepareLexiconAssets` 先按锁定文件核对 SHA-256，再复制到 `app/build/generated/cnime-assets/lexicon/`。
  - 本机没有缓存时，`fetchBuildAssets` 会调用 `scripts/fetch-build-assets.ps1` 下载数据包，需要 PowerShell 7 和 7-Zip。
  - 也可以用 `CNIME_DATA_DIR` 指向已解压的数据包。
- **打包与加载**：
  - 两个文件在 APK 里不压缩存放（`noCompress`），运行时用 `AssetFileDescriptor` 经 `loadLexiconFds` 直接从 APK 内存映射，不复制到手机存储。
  - Batch 1A 优化后，APK 映射路径改走 `open_file_range_trusted`（安装期由系统 APK 签名校验且安装目录只读，构建期已核对 `build-assets.lock.json` 的 `SHA-256`），保留头部结构与偏移合法性检查并跳过启动时对 54.7 MB 数据区的全量 `crc32` 扫盘；`filesDir` 开发覆盖文件仍走完整 `crc32`。
  - 同时 `V5Index` 单音节词条改用 `RwLock<Vec<OneSyllableSlot>>` `O(log B)` 按需惰性解压（不再启动全量预解压约 4 万个块，且支持 `onTrimMemory` 驱逐释放），`HybridLanguageModel` 改为零拷贝 `mmap` 开放寻址词表（静态常驻堆由 `5.3 MiB` 降至 `< 1.1 MiB`）。
  - 加载在后台线程进行，加载完成之前用 `ime-ffi` 内置的几十个词顶着；加载完成后会自动回主线程重解码当前在框拼音。
- **开发覆盖**：在 `filesDir` 放入 `lexicon.v5`（可另放 `hybrid-lm.bin`）时，优先用这份，方便不重新打包就试新数据（完整 CRC 校验）。

在 SH-51C（Android 14，外部应用 `am force-stop` 冷启动口径）上的实测：
- **加载耗时**：从 APK 映射加载词库 + 语言模型 **`264 ms`**（较 Batch 1A 前基线 `440 ms` 下降 **40%**）。
- **解码耗时**：常规拼音按键 `3.5–10.9 ms`（含全量 55 MB 词库与模糊音/简繁转换）。
- **内存与测量口径**：
  - 设置页（`SettingsActivity`）和输入法服务共享同一进程（确保设置切换即时通知输入法且无跨进程文件锁冲突）。测量纯输入法内存时，先 `adb shell am force-stop link.socie.ime`，再到外部应用调出键盘并执行 `dumpsys meminfo -d link.socie.ime`。
  - 外部应用实测 `Native Heap Alloc 29.9 MB`（较 Batch 1A 前 `43.5 MB` 下降 **31%**）。
- **APK 大小与 16 KB 对齐**（2026-12-21，`data-2026.12.21` 含未压缩 `system.lexicon` 37.0 MB + `lattice-lm.bin` 40.7 MB）：
  - 双 ABI（`arm64-v8a` + `x86_64`）未签名 Release APK 约 `103.0 MB`（其中 `classes.dex` 仅 `0.73 MB`）；设置 `CNIME_ANDROID_ABIS=arm64-v8a` 仅打真机包约 `90.1 MB`。
  - `arm64-v8a` 与 `x86_64` 全部 ELF `LOAD` 段已验证 `0x4000`（16 KB）对齐，且通过 `zipalign -c -P 16 4` 校验。

## 一键构建与发布验收 APK（已锁定 Gradle 8.12 Wrapper）

在 `manongime` 仓库根目录下：

```powershell
# 一键执行 Rust FFI/P2P 单测 + Android JVM 单测 + lintVitalRelease + Release APK + 16 KB 对齐与隐私清查
pwsh -NoProfile -File .\projects\cnime\scripts\build-android-release.ps1 -Abis arm64-v8a -VersionName 0.1.0 -OutputRoot .\out\android-release
# 或仅通过 Gradle 本地构建 Debug / Release
cd projects\cnime\platforms\android
.\gradlew.bat assembleDebug
.\gradlew.bat assembleRelease
```

`assembleDebug` / `assembleRelease` 产物位于 `app\build\outputs\apk\debug\app-debug.apk` 与 `app\build\outputs\apk\release\app-release-unsigned.apk`（在 `platforms/android/keystore.properties` 或环境变量 `CNIME_KEYSTORE_PATH` / `CNIME_KEYSTORE_PASSWORD` / `CNIME_KEY_ALIAS` / `CNIME_KEY_PASSWORD` 配置签名后自动输出已签名 `app-release.apk`；支持 `CNIME_ANDROID_ABIS=arm64-v8a`、`CNIME_VERSION_NAME`、`CNIME_VERSION_CODE` 覆盖）：

- **GitHub Actions 自动发布（`.github/workflows/release.yml`）**：
  - 推送 `v*` 标签、每天定时（`main`）或手动 `workflow_dispatch` 时，`build-android` 任务会自动在 `ubuntu-latest` 编译 `arm64-v8a` Release APK、核验 16 KB ELF 对齐、`zipalign -c -P 16 4`、`apksigner verify` 与 CE-only 隐私清单，并附带 `SHA256SUMS-android.txt`。只有 `v*` 标签会随 Windows/macOS 产物一起发布到 GitHub Release；其余运行只构建和校验，安装包在该次运行的 Artifacts 里保留 7 天。
  - 在仓库 Secrets 中配置 `ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASSWORD` 后自动使用固定发布签名（`MaNongIme-<tag>-android-arm64.apk`，支持覆盖升级）；未配置时自动以临时自签名证书输出可直接安装的 `MaNongIme-<tag>-android-arm64-adhoc.apk`。

### 电脑协同配对排查要点

- 电脑端默认关闭 P2P 监听，首次配对前需在电脑设置中开启「手机协同 / 允许手机连接」。
- 局域网直连要求手机与电脑处于同一可互通网段；跨网段或外网场景请在双端登录绑定 `imehub.socie.link` 跨网账号。
- Windows 升级新版后 `MaNongImeHost.exe` 位于新版本哈希目录，首次开启监听时请允许 Windows 防火墙放行当前版本程序。
- 用 `cargo-ndk` 为 `arm64-v8a` / `x86_64` 编译 16 KB 页对齐（Android 15+）的 `libcnime_ffi.so`，放进 `app/src/main/jniLibs`。
- 用 `ime-ffi` 的 `bindgen` feature 生成 `uniffi.ime_ffi` Kotlin 绑定。
- 核对并复制词库（见「词库」）；执行 `.\gradlew.bat :app:testDebugUnitTest` 可离线运行 JVM 单元测试。

需要的环境：
- Android SDK（compileSdk 35）和 NDK。没设 `ANDROID_NDK_HOME` 时，取 SDK 的 `ndk/` 下版本号最大的那个。
- Rust 的 `aarch64-linux-android`、`x86_64-linux-android` 两个 target，以及 `cargo-ndk`。
- Windows 上要能找到 Ninja：构建时设了 `CMAKE_GENERATOR=Ninja`，给要用 CMake 编译的 C 依赖用。
- 本机没有缓存的数据包时，还要 PowerShell 7（`pwsh`）和 7-Zip（默认 `C:\Program Files\7-Zip\7z.exe`）。

设 `CNIME_SKIP_RUST_BUILD=1` 可以跳过 Rust 编译和绑定生成，直接用已有的 `jniLibs` 和绑定。
