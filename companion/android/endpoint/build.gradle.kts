import com.android.build.api.artifact.SingleArtifact

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

repositories {
    google()
    mavenCentral()
}

// Only the personal DJ build includes this project. Build our Android host, never Roon.
val inputsDir = layout.buildDirectory.dir("inputs")
val prepareEndpoint = tasks.register<Exec>("prepareEndpoint") {
    inputs.file("prepare.sh")
    outputs.dir(inputsDir)
    commandLine("bash", "prepare.sh", inputsDir.get().asFile.absolutePath)
}

android {
    namespace = "io.github.muness.roonbridge"
    compileSdk = 35
    ndkVersion = "28.2.13676358"
    defaultConfig {
        applicationId = "io.github.muness.roonbridge"
        minSdk = 26
        targetSdk = 35
        versionCode = 65
        versionName = "1.0.5-hiphi.2"
        manifestPlaceholders["playbackServiceUrl"] = "https://hiphi-cloud-playback.open-horizons.workers.dev"
    }
    sourceSets {
        getByName("main") {
            setRoot("build/inputs/main")
            java.srcDirs("src/main/java", "../folding")
        }
        getByName("release") { manifest.srcFile("build/inputs/shared/AndroidManifest.xml") }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    packaging.jniLibs {
        useLegacyPackaging = true
        // Preserve the audited ARM64 runtime and its executable entry points byte for byte.
        keepDebugSymbols += "**/*.so"
    }
}

kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }

dependencies {
    implementation("androidx.window:window:1.4.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
}

tasks.named("preBuild").configure { dependsOn(prepareEndpoint) }
val shell = configurations.create("shell") { isCanBeResolved = false }
androidComponents.onVariants(androidComponents.selector().withBuildType("release")) {
    artifacts.add(shell.name, it.artifacts.get(SingleArtifact.APK)) { type = "directory" }
}
