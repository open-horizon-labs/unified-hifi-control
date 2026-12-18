plugins { id("com.android.library") }

val workspace = projectDir.resolve("../../..").canonicalFile
val lock = providers.fileContents(layout.projectDirectory.file("../../../Cargo.lock")).asText.get()
val verifier = lock.substringAfter("name = \"rustls-platform-verifier-android\"\nversion = \"")
    .substringBefore('"')

repositories {
    maven("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/") {
        content { includeModule("rustls", "rustls-platform-verifier") }
    }
    mavenCentral()
}

dependencies { implementation("rustls:rustls-platform-verifier:$verifier") }

android {
    namespace = "com.openhorizonlabs.hiphi"
    compileSdk = 35
    ndkVersion = "28.2.13676358"
    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }
    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("native"))
}

val ndk = androidComponents.sdkComponents.ndkDirectory
val buildEngine by tasks.registering(Exec::class) {
    workingDir(workspace)
    // Cargo owns dependency tracking across the entire workspace.
    environment("ANDROID_NDK_HOME", ndk.get().asFile.absolutePath)
    commandLine("bash", "crates/phone/android/build-native.sh", "release",
        layout.buildDirectory.dir("native").get().asFile.absolutePath)
}
tasks.named("preBuild").configure { dependsOn(buildEngine) }
