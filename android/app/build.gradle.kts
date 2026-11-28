import javax.inject.Inject

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

val ndkVersionUsed = "29.0.14206865"
// The ABIs built and packaged: all three unless `carplay.abis` names some, for example
// `-Pcarplay.abis=arm64-v8a,armeabi-v7a` for head units only (x86_64 is for the emulator).
val rustAbis = providers.gradleProperty("carplay.abis").orNull
    ?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }
    ?: listOf("arm64-v8a", "armeabi-v7a", "x86_64")
val minSdkUsed = 29

// The key the release build is signed with (docs/ci.md): each setting from the Gradle
// property `carplay.signing.<name>`, else from its environment variable. With none of them
// the release build is signed with the debug key; with only some, the build stops.
val signingSettings = mapOf(
    "storeFile" to "CARPLAY_SIGNING_STORE_FILE",
    "storePassword" to "CARPLAY_SIGNING_STORE_PASSWORD",
    "keyAlias" to "CARPLAY_SIGNING_KEY_ALIAS",
    "keyPassword" to "CARPLAY_SIGNING_KEY_PASSWORD",
)
val releaseSigning: Map<String, String> = signingSettings.mapNotNull { (name, variable) ->
    val value = providers.gradleProperty("carplay.signing.$name").orNull
        ?: providers.environmentVariable(variable).orNull
    value?.takeIf { it.isNotEmpty() }?.let { name to it }
}.toMap()
if (releaseSigning.isNotEmpty() && releaseSigning.size < signingSettings.size) {
    val missing = signingSettings.filterKeys { it !in releaseSigning }
        .map { (name, variable) -> "carplay.signing.$name ($variable)" }
    throw GradleException("Release signing is missing ${missing.joinToString()}")
}

android {
    namespace = "rs.carplay.receiver"
    compileSdk = 37
    ndkVersion = ndkVersionUsed

    defaultConfig {
        applicationId = "rs.carplay.receiver"
        minSdk = minSdkUsed
        targetSdk = 36
        versionCode = 1
        versionName = "0.0.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk {
            abiFilters += rustAbis
        }
    }

    signingConfigs {
        if (releaseSigning.isNotEmpty()) {
            create("release") {
                storeFile = file(releaseSigning.getValue("storeFile"))
                storePassword = releaseSigning.getValue("storePassword")
                keyAlias = releaseSigning.getValue("keyAlias")
                keyPassword = releaseSigning.getValue("keyPassword")
            }
        }
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = true
            // Drops the AndroidX resources nothing references (resources.arsc 478 KB to
            // 101 KB); every resource of the app's own is reachable and stays.
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Signed with the release key when one is given (above), else with the debug key
            // so a local release build installs.
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
    }

    packaging {
        jniLibs {
            // Keep the library uncompressed and page-aligned (loaded straight from the APK).
            useLegacyPackaging = false
        }
    }
}

/**
 * Builds `libcarplay_android.so` for every ABI with cargo-ndk into [outputDir]
 * (`<abi>/libcarplay_android.so`), from the Rust workspace two directories up. Cargo
 * decides what is out of date, so the task always runs.
 */
abstract class CargoNdk : DefaultTask() {
    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @get:Input
    abstract val profile: Property<String>

    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val platform: Property<Int>

    @get:Input
    abstract val cargo: Property<String>

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:Internal
    abstract val ndkDir: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    @TaskAction
    fun build() {
        val args = mutableListOf(cargo.get(), "ndk")
        abis.get().forEach { args += listOf("-t", it) }
        args += listOf("-P", platform.get().toString(), "-o", outputDir.get().asFile.absolutePath)
        args += listOf("build", "-p", "carplay-android")
        if (profile.get() == "release") args += "--release"
        exec.exec {
            workingDir = workspace.get().asFile
            environment("ANDROID_NDK_HOME", ndkDir.get().asFile.absolutePath)
            commandLine(args)
        }
    }
}

val cargoNdk = tasks.register<CargoNdk>("cargoNdk") {
    group = "build"
    description = "Builds the Rust library for the app's ABIs"
    outputDir.set(layout.buildDirectory.dir("rustJniLibs"))
    profile.set(providers.gradleProperty("carplay.rustProfile").orElse("release"))
    abis.set(rustAbis)
    platform.set(minSdkUsed)
    val home = providers.systemProperty("user.home").get()
    val defaultCargo = file("$home/.cargo/bin/cargo").takeIf { it.exists() }?.absolutePath ?: "cargo"
    cargo.set(providers.environmentVariable("CARGO").orElse(defaultCargo))
    workspace.set(rootProject.layout.projectDirectory.dir(".."))
    ndkDir.set(androidComponents.sdkComponents.sdkDirectory.map { it.dir("ndk/$ndkVersionUsed") })
    outputs.upToDateWhen { false }
}

androidComponents {
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoNdk, CargoNdk::outputDir)
    }
}

/**
 * Builds the Rust library for this computer (`cargo build -p carplay-android --lib`, debug),
 * for the JVM tests that call it: the language and the catalog's words (`Native.setLanguage`,
 * `Native.text`). Cargo decides what is out of date, so the task always runs.
 */
abstract class CargoHost : DefaultTask() {
    @get:Input
    abstract val cargo: Property<String>

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:Inject
    abstract val exec: ExecOperations

    @TaskAction
    fun build() {
        exec.exec {
            workingDir = workspace.get().asFile
            commandLine(cargo.get(), "build", "-p", "carplay-android", "--lib")
        }
    }
}

val cargoHost = tasks.register<CargoHost>("cargoHost") {
    group = "build"
    description = "Builds the Rust library for this computer, for the JVM tests"
    val home = providers.systemProperty("user.home").get()
    val defaultCargo = file("$home/.cargo/bin/cargo").takeIf { it.exists() }?.absolutePath ?: "cargo"
    cargo.set(providers.environmentVariable("CARGO").orElse(defaultCargo))
    workspace.set(rootProject.layout.projectDirectory.dir(".."))
    outputs.upToDateWhen { false }
}

// Where cargoHost's library lands: the workspace's target directory, or CARGO_TARGET_DIR's.
val hostLibraryDir: String = providers.environmentVariable("CARGO_TARGET_DIR")
    .orElse(rootProject.layout.projectDirectory.dir("../target").asFile.absolutePath)
    .get() + "/debug"

tasks.withType<Test>().configureEach {
    dependsOn(cargoHost)
    systemProperty("java.library.path", hostLibraryDir)
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2026.09.00")
    implementation(composeBom)
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.core:core-ktx:1.19.1")
    implementation("androidx.core:core-splashscreen:1.2.0")

    // JVM tests (`./gradlew testDebugUnitTest`): the Bluetooth pairing window.
    testImplementation("junit:junit:4.13.2")

    // Device tests (`./gradlew connectedDebugAndroidTest`): the Opus microphone encoder.
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("androidx.test:runner:1.7.0")
}
