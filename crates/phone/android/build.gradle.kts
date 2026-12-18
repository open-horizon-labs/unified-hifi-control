plugins { id("com.android.library") }

val workspace = projectDir.resolve("../../..").canonicalFile
val lock = providers.fileContents(layout.projectDirectory.file("../../../Cargo.lock")).asText.get()
val verifier = Regex("""name = "rustls-platform-verifier-android"\s+version = "([^"]+)"""")
    .find(lock)?.groupValues?.get(1) ?: error("No Android TLS verifier in Cargo.lock")

repositories {
    maven("https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven/") {
        content { includeModule("org.rustls", "rustls-platform-verifier") }
    }
    google()
    mavenCentral()
}

dependencies {
    implementation("org.rustls:rustls-platform-verifier:$verifier")
    // The verifier is Kotlin, but its published POM declares no dependencies.
    implementation("org.jetbrains.kotlin:kotlin-stdlib:2.1.21")
}

android {
    namespace = "com.openhorizonlabs.hiphi"
    compileSdk = 35
    ndkVersion = "28.2.13676358"
    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
}

abstract class BuildEngine : Exec() {
    @get:OutputDirectory abstract val jniDir: DirectoryProperty
}

val sdk = androidComponents.sdkComponents.sdkDirectory
val ndkVersion = android.ndkVersion
androidComponents.onVariants { variant ->
    val profile = if (variant.debuggable) "debug" else "release"
    val native = tasks.register<BuildEngine>("buildEngine${variant.name.replaceFirstChar { it.uppercase() }}") {
        workingDir(workspace)
        // Cargo owns dependency tracking across the entire workspace.
        outputs.upToDateWhen { false }
        environment("ANDROID_NDK_HOME", sdk.get().dir("ndk/$ndkVersion").asFile.absolutePath)
        doFirst {
            commandLine("bash", "crates/phone/android/build-native.sh", profile, jniDir.get().asFile.absolutePath)
        }
    }
    variant.sources.jniLibs!!.addGeneratedSourceDirectory(native, BuildEngine::jniDir)
}
