// The Kotlin side of ADR 20261220-17 §5: the shared Media3 module and the Polestar 2 (AAOS) app.
// The Dioxus phone/TV build does not use this project: `dx` copies android/media in as a submodule.
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "traktor-google-drive-android"
include(":media", ":automotive")
