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

// JNA's aar, unpacked: its classes and libjnidispatch.so for the ABIs the app ships (crates/app/build-android.sh).
val jnaVersion = "5.17.0"
val jnaAar: Configuration by configurations.creating { isTransitive = false }
val unpackJna by tasks.registering(Sync::class) {
    from({ zipTree(jnaAar.singleFile) }) {
        include("classes.jar", "jni/arm64-v8a/**", "jni/armeabi-v7a/**", "jni/x86_64/**")
    }
    into(layout.buildDirectory.dir("jna"))
}
val jnaClasses = layout.buildDirectory.file("jna/classes.jar")
android.sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("jna/jni"))
tasks.named("preBuild") { dependsOn(unpackJna) }

// Robolectric's Android runtimes, resolved by Gradle: Robolectric's own download from Maven, during the tests, has no
// cache in CI and no retry, and failed runs at random. These are the ones Robolectric 4.14.1 asks for: minSdk (8.0),
// the tests' SDK 34 (14), and its newest (15), which it always loads. A missing one fails the test by name.
val robolectricRuntimes = listOf("8.0.0_r4-robolectric-r1-i7", "14-robolectric-10818077-i7", "15-robolectric-12650502-i7")
    // One configuration each: a single one would keep only the highest version.
    .map { configurations.detachedConfiguration(dependencies.create("org.robolectric:android-all-instrumented:$it")).apply { isTransitive = false } }
val robolectricJars by tasks.registering(Sync::class) {
    from(robolectricRuntimes)
    into(layout.buildDirectory.dir("robolectric"))
}

dependencies {
    implementation("androidx.media3:media3-session:1.8.0")
    implementation("androidx.media3:media3-exoplayer:1.8.0")
    implementation("androidx.media3:media3-datasource:1.8.0")
    implementation("androidx.security:security-crypto:1.1.0-alpha06")
    // MediaBridge's Back handling in the Dioxus app, whose activity is an AppCompatActivity.
    implementation("androidx.activity:activity:1.9.3")
    // UniFFI's Kotlin bindings call the .so through JNA. Its aar carries libjnidispatch.so for armeabi, mips,
    // mips64 and x86 too, which would make the APK claim those ABIs: unpackJna keeps only the app's three.
    implementation(files(jnaClasses).builtBy(unpackJna))
    jnaAar("net.java.dev.jna:jna:$jnaVersion@aar")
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
    dependsOn(robolectricJars)
    systemProperty("robolectric.offline", "true")
    systemProperty("robolectric.dependency.dir", layout.buildDirectory.dir("robolectric").get().asFile.path)
}
