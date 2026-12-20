// The versions the Dioxus spike built with (ADR 20261220-17, "Spike findings"), so android/media compiles
// the same way here and inside the Gradle project `dx` generates.
plugins {
    id("com.android.application") version "8.7.0" apply false
    id("com.android.library") version "8.7.0" apply false
    id("org.jetbrains.kotlin.android") version "2.0.20" apply false
}
