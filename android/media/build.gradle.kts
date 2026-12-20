// The shared Media3 module (ADR 20261220-17 §5). Used two ways:
// - here, by android/automotive (the Polestar 2 app);
// - copied into the Gradle project `dx` generates for the phone/TV build, as a manganis FFI plugin
//   (`#[manganis::ffi("android/media")]`). The plugin versions come from that root project.
plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.tgd.media"
    compileSdk = 36
    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    // libtgd_mobile_ffi.so and its UniFFI bindings, built by scripts/build-mobile-ffi.sh (gitignored).
    sourceSets["main"].jniLibs.srcDir("generated/jniLibs")
    sourceSets["main"].kotlin.srcDir("generated/kotlin")
    testOptions.unitTests.isIncludeAndroidResources = true
}

kotlin { jvmToolchain(17) }

dependencies {
    implementation("androidx.media3:media3-session:1.8.0")
    implementation("androidx.media3:media3-exoplayer:1.8.0")
    implementation("androidx.media3:media3-datasource:1.8.0")
    implementation("androidx.security:security-crypto:1.1.0-alpha06")
    // MediaBridge's Back handling in the Dioxus app, whose activity is an AppCompatActivity.
    implementation("androidx.activity:activity:1.9.3")
    // UniFFI's Kotlin bindings call the .so through JNA; the aar carries jnidispatch for every ABI.
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.robolectric:robolectric:4.14.1")
}

// Builds the Rust side before anything compiles, when this module sits in the repo (not in a dx copy).
// -Ptgd.skipRust=true skips it (CI that ships prebuilt libraries); -Ptgd.rustProfile=debug builds faster.
val repoRoot = file("../..")
val ffiScript = File(repoRoot, "scripts/build-mobile-ffi.sh")
if (ffiScript.exists() && findProperty("tgd.skipRust") != "true") {
    val buildRustFfi by tasks.registering(Exec::class) {
        description = "Builds crates/mobile-ffi for Android and generates its Kotlin bindings"
        workingDir = repoRoot
        val profile = findProperty("tgd.rustProfile") ?: "release"
        commandLine(listOfNotNull(ffiScript.path, if (profile == "release") "--release" else null))
        inputs.dir(File(repoRoot, "crates/mobile-ffi/src"))
        inputs.dir(File(repoRoot, "crates/core/src"))
        inputs.dir(File(repoRoot, "crates/dj-engine/src"))
        inputs.file(File(repoRoot, "Cargo.lock"))
        inputs.property("profile", profile)
        outputs.dir("generated")
    }
    tasks.named("preBuild") { dependsOn(buildRustFfi) }
}

tasks.withType<Test>().configureEach {
    testLogging { events("passed", "skipped", "failed") }
}
