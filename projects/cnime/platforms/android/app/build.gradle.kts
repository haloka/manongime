import groovy.json.JsonSlurper
import java.io.File
import java.security.MessageDigest
import java.util.Properties
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "link.socie.ime"
    compileSdk = 35
    val existingNdkHome = System.getenv("ANDROID_NDK_HOME")?.takeIf { it.isNotBlank() }
    val sdkNdkDir = File(sdkDirectory, "ndk")
    if (existingNdkHome != null && File(existingNdkHome).isDirectory) {
        val ndkFile = File(existingNdkHome).canonicalFile
        val sdkNdkCanonical = runCatching { sdkNdkDir.canonicalFile }.getOrNull()
        if (sdkNdkCanonical != null && ndkFile.parentFile == sdkNdkCanonical) {
            ndkVersion = ndkFile.name
        } else {
            ndkPath = ndkFile.absolutePath
        }
    } else {
        val detectedNdkName = sdkNdkDir
            .listFiles()
            ?.filter { it.isDirectory }
            ?.maxWithOrNull(
                compareBy<File> { f ->
                    val parts = f.name.split('.').map { it.toIntOrNull() ?: 0 }
                    (parts.getOrElse(0) { 0 }.toLong() shl 40) +
                        (parts.getOrElse(1) { 0 }.toLong() shl 20) +
                        parts.getOrElse(2) { 0 }.toLong()
                }
            )
            ?.name
        if (detectedNdkName != null) {
            ndkVersion = detectedNdkName
        }
    }

    val requestedAbis = System.getenv("CNIME_ANDROID_ABIS")
        ?.split(',')
        ?.map { it.trim() }
        ?.filter { it == "arm64-v8a" || it == "x86_64" }
        ?.takeIf { it.isNotEmpty() }
        ?: listOf("arm64-v8a", "x86_64")
    val appVersionCode = System.getenv("CNIME_VERSION_CODE")?.trim()?.toIntOrNull()?.coerceAtLeast(1) ?: 1
    val appVersionName = System.getenv("CNIME_VERSION_NAME")?.trim()?.takeIf { it.isNotEmpty() } ?: "0.1.0"

    defaultConfig {
        applicationId = "link.socie.ime"
        minSdk = 28
        targetSdk = 35
        versionCode = appVersionCode
        versionName = appVersionName

        ndk {
            abiFilters += requestedAbis
        }
    }

    val keystorePropsFile = rootProject.file("keystore.properties")
    val keystoreProps = Properties().apply {
        if (keystorePropsFile.isFile) {
            keystorePropsFile.inputStream().use { load(it) }
        }
    }
    val releaseStorePath = System.getenv("CNIME_KEYSTORE_PATH")?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty("storeFile")?.takeIf { it.isNotBlank() }
    val releaseStorePass = System.getenv("CNIME_KEYSTORE_PASSWORD")?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty("storePassword")?.takeIf { it.isNotBlank() }
    val releaseKeyAlias = System.getenv("CNIME_KEY_ALIAS")?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty("keyAlias")?.takeIf { it.isNotBlank() }
    val releaseKeyPass = System.getenv("CNIME_KEY_PASSWORD")?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty("keyPassword")?.takeIf { it.isNotBlank() }
    val hasReleaseSigning = releaseStorePath != null &&
        File(releaseStorePath).isFile &&
        releaseStorePass != null &&
        releaseKeyAlias != null &&
        releaseKeyPass != null

    if (hasReleaseSigning) {
        signingConfigs {
            create("release") {
                storeFile = File(releaseStorePath!!)
                storePassword = releaseStorePass
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPass
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    packaging {
        jniLibs {
            // Keep .so uncompressed and 16 KB page-aligned for Android 15+ devices.
            useLegacyPackaging = false
        }
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets {
        getByName("main") {
            java.srcDir(layout.buildDirectory.dir("generated/source/uniffi/java"))
            assets.srcDir(layout.buildDirectory.dir("generated/cnime-assets"))
        }
    }

    androidResources {
        // The engine maps these straight out of the APK through AssetFileDescriptor,
        // which only works for entries stored uncompressed.
        noCompress += listOf("lexicon", "bin")
    }
}

val rustWorkspaceDir = rootProject.file("../..")
val uniffiOutDir = layout.buildDirectory.dir("generated/source/uniffi/java")
val sdkDirectory = android.sdkDirectory

val buildRustJniLibs by tasks.registering(Exec::class) {
    onlyIf { System.getenv("CNIME_SKIP_RUST_BUILD") == null }
    workingDir = rustWorkspaceDir
    environment("ANDROID_HOME", sdkDirectory.absolutePath)
    val existingNdk = System.getenv("ANDROID_NDK_HOME")
    if (existingNdk.isNullOrBlank()) {
        val ndkRoot = File(sdkDirectory, "ndk")
        val detectedNdk = ndkRoot.listFiles()
            ?.filter { it.isDirectory }
            ?.maxByOrNull { it.name }
        if (detectedNdk != null) {
            environment("ANDROID_NDK_HOME", detectedNdk.absolutePath)
        }
    }
    if (System.getProperty("os.name").lowercase().contains("win")) {
        environment("CMAKE_GENERATOR", "Ninja")
    }
    val userHome = File(System.getProperty("user.home")).canonicalPath
    val cargoHome = File(
        System.getenv("CARGO_HOME")?.takeIf { it.isNotBlank() } ?: File(userHome, ".cargo").path
    ).canonicalPath
    val rustupHome = File(
        System.getenv("RUSTUP_HOME")?.takeIf { it.isNotBlank() } ?: File(userHome, ".rustup").path
    ).canonicalPath
    val repoRoot = rustWorkspaceDir.parentFile.parentFile.canonicalPath
    val rustFlags = mutableListOf<String>()
    val existingEncoded = System.getenv("CARGO_ENCODED_RUSTFLAGS")
    if (!existingEncoded.isNullOrBlank()) {
        rustFlags.addAll(existingEncoded.split('\u001f').filter { it.isNotBlank() })
    } else {
        System.getenv("RUSTFLAGS")
            ?.trim()
            ?.takeIf { it.isNotEmpty() }
            ?.split(Regex("\\s+"))
            ?.let { rustFlags.addAll(it) }
    }
    rustFlags.add("--remap-path-prefix=$userHome=/user")
    rustFlags.add("--remap-path-prefix=$cargoHome=/cargo")
    rustFlags.add("--remap-path-prefix=$rustupHome=/rustup")
    rustFlags.add("--remap-path-prefix=$repoRoot=/src")
    // Android 15+ 16 KB ELF page-size alignment for arm64-v8a / x86_64 shared libraries.
    rustFlags.add("-C")
    rustFlags.add("link-arg=-Wl,-z,max-page-size=16384")
    environment.remove("RUSTFLAGS")
    environment("CARGO_ENCODED_RUSTFLAGS", rustFlags.joinToString("\u001f"))
    val ndkArgs = mutableListOf("cargo", "ndk")
    for (abi in android.defaultConfig.ndk.abiFilters) {
        ndkArgs += listOf("-t", abi)
    }
    ndkArgs += listOf(
        "-o",
        file("src/main/jniLibs").absolutePath,
        "build",
        "--release",
        "-p",
        "ime-ffi",
    )
    commandLine(ndkArgs)
}

val hostOsName = System.getProperty("os.name").lowercase()
val hostFfiLibFile = File(
    rustWorkspaceDir,
    when {
        hostOsName.contains("win") -> "target/debug/cnime_ffi.dll"
        hostOsName.contains("mac") -> "target/debug/libcnime_ffi.dylib"
        else -> "target/debug/libcnime_ffi.so"
    },
)

val buildHostFfiForBindgen by tasks.registering(Exec::class) {
    // Workspace release profile sets `strip = "symbols"`, which strips .symtab from Android release
    // .so files. Build the unstripped host debug cdylib so uniffi-bindgen always has full metadata.
    onlyIf { System.getenv("CNIME_SKIP_RUST_BUILD") == null }
    workingDir = rustWorkspaceDir
    commandLine("cargo", "build", "-p", "ime-ffi", "--lib")
}

val generateUniFfiBindings by tasks.registering(Exec::class) {
    onlyIf { System.getenv("CNIME_SKIP_RUST_BUILD") == null }
    dependsOn(buildRustJniLibs, buildHostFfiForBindgen)
    workingDir = rustWorkspaceDir
    commandLine(
        "cargo",
        "run",
        "-p",
        "ime-ffi",
        "--features",
        "bindgen",
        "--bin",
        "uniffi-bindgen",
        "--",
        "--library",
        hostFfiLibFile.absolutePath,
        "--out-dir",
        uniffiOutDir.get().asFile.absolutePath,
    )
}

// ---------------------------------------------------------------------------------------------
// Lexicon and language model from the locked data bundle (config/build-assets.lock.json), the
// same files the Windows release installs. CNIME_DATA_DIR may point at an extracted bundle.

val buildAssetsLock = File(rustWorkspaceDir, "config/build-assets.lock.json")
val lexiconAssetsDir = layout.buildDirectory.dir("generated/cnime-assets")

/** Path inside the data bundle -> path inside the APK's assets. */
val bundledDataFiles = linkedMapOf(
    "system.lexicon" to "lexicon/system.lexicon",
    "model-runtime/lattice-lm.bin" to "lexicon/lattice-lm.bin",
)

fun readBuildAssetsLock(): Map<*, *> = JsonSlurper().parse(buildAssetsLock) as Map<*, *>

fun lockedDataDir(lock: Map<*, *>): File {
    System.getenv("CNIME_DATA_DIR")?.takeIf { it.isNotBlank() }?.let { return File(it) }
    val archiveSha = (lock["archive_sha256"] as String).uppercase()
    return File(rustWorkspaceDir, "data-local/cache/build-assets/${archiveSha.take(16)}-${lock["bundle_id"]}/files")
}

fun sha256Hex(file: File): String {
    val digest = MessageDigest.getInstance("SHA-256")
    file.inputStream().use { input ->
        val buffer = ByteArray(1 shl 16)
        while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            digest.update(buffer, 0, n)
        }
    }
    return digest.digest().joinToString("") { "%02X".format(it) }
}

val fetchBuildAssets by tasks.registering(Exec::class) {
    description = "Downloads and verifies the locked data bundle when it is not cached yet."
    workingDir = rustWorkspaceDir
    onlyIf {
        if (System.getenv("CNIME_SKIP_LEXICON_ASSETS") != null) return@onlyIf false
        val dir = lockedDataDir(readBuildAssetsLock())
        bundledDataFiles.keys.any { !File(dir, it).isFile }
    }
    commandLine("pwsh", "-NoProfile", "-File", "scripts/fetch-build-assets.ps1", "-SkipOnnxRuntime", "-SkipWindowsFont")
}

val prepareLexiconAssets by tasks.registering {
    description = "Copies the locked lexicon and language model into the APK assets after checking SHA-256."
    dependsOn(fetchBuildAssets)
    onlyIf { System.getenv("CNIME_SKIP_LEXICON_ASSETS") == null }
    inputs.file(buildAssetsLock)
    inputs.property("dataDirOverride", System.getenv("CNIME_DATA_DIR") ?: "")
    outputs.dir(lexiconAssetsDir)
    doLast {
        val lock = readBuildAssetsLock()
        val dataDir = lockedDataDir(lock)
        val entries = (lock["files"] as List<*>).map { it as Map<*, *> }.associateBy { it["path"] as String }
        val out = lexiconAssetsDir.get().asFile
        out.deleteRecursively()
        for ((bundlePath, assetPath) in bundledDataFiles) {
            val entry = entries[bundlePath] ?: throw GradleException("build-assets.lock.json lists no $bundlePath")
            val source = File(dataDir, bundlePath)
            if (!source.isFile) {
                throw GradleException("Missing $source: run scripts/fetch-build-assets.ps1 or set CNIME_DATA_DIR")
            }
            val bytes = (entry["bytes"] as Number).toLong()
            if (source.length() != bytes) {
                throw GradleException("$bundlePath size mismatch: expected $bytes, found ${source.length()}")
            }
            val sha = sha256Hex(source)
            if (!sha.equals(entry["sha256"] as String, ignoreCase = true)) {
                throw GradleException("$bundlePath SHA-256 mismatch: expected ${entry["sha256"]}, found $sha")
            }
            source.copyTo(File(out, assetPath), overwrite = true)
        }
        File(out, "lexicon/bundle_id.txt").writeText("${lock["bundle_id"]}\n")
    }
}

tasks.named("preBuild") {
    dependsOn(generateUniFfiBindings)
    dependsOn(prepareLexiconAssets)
}

tasks.withType<KotlinCompile>().configureEach {
    dependsOn(generateUniFfiBindings)
}

val rustlsVerifierVersion: String = run {
    val lockFile = File(rustWorkspaceDir, "Cargo.lock")
    if (lockFile.isFile) {
        Regex("""name\s*=\s*"rustls-platform-verifier-android"\s+version\s*=\s*"([^"]+)"""")
            .find(lockFile.readText())
            ?.groupValues
            ?.getOrNull(1)
            ?: "0.2.0"
    } else {
        "0.2.0"
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("net.java.dev.jna:jna:5.15.0@aar")
    implementation("org.rustls:rustls-platform-verifier:$rustlsVerifierVersion")
    testImplementation("junit:junit:4.13.2")
}
