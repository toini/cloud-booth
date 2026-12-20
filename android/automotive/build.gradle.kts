// The Polestar 2 app (Android Automotive OS): android/media's library service, a sign-in screen, and
// nothing else. The car draws the media UI from the service's browse tree (ADR 20261220-17 §5).
plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.tgd.automotive"
    compileSdk = 36
    // The NDK scripts/build-mobile-ffi.sh builds with; AGP strips the native libraries with it.
    ndkVersion = "28.2.13676358"
    defaultConfig {
        applicationId = "io.github.toini.cloudbooth.car"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }
    buildFeatures { buildConfig = true }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            // No signingConfig here: the upload keystore stays out of the repo (CLAUDE.md, Secrets).
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { jvmToolchain(17) }

dependencies {
    implementation(project(":media"))
    implementation("androidx.media3:media3-session:1.8.0")
}
