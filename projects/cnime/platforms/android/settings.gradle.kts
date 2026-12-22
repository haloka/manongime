pluginManagement {
    repositories {
        google()
        // Google's mirror of Maven Central goes first: Central answers shared CI addresses with
        // HTTP 429, and the plugin portal only redirects back to it.
        maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }
        mavenCentral()
        // org.rustls is published only here, so never ask the other repositories for it.
        exclusiveContent {
            forRepository {
                maven { url = uri("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/") }
            }
            filter { includeGroup("org.rustls") }
        }
    }
}

rootProject.name = "MaNongImeAndroid"
include(":app")
