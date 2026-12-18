plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

repositories {
    google()
    mavenCentral()
    maven("https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven/") {
        content { includeModule("org.rustls", "rustls-platform-verifier") }
    }
}

val personalRoonBridge = findProject(":roonpackager") != null

android {
    namespace = "com.openhorizonlabs.hiphi.dj"
    compileSdk = 36
    ndkVersion = "28.2.13676358"
    defaultConfig {
        applicationId = "com.openhorizonlabs.hiphi.dj"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk { abiFilters += "arm64-v8a" }
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    buildFeatures { compose = true }
    sourceSets.getByName("main").java.srcDir("../folding")
    if (personalRoonBridge) {
        sourceSets {
            getByName("main").java.srcDir("src/roonBridge/java")
            getByName("test").java.srcDir("src/roonBridgeTest/java")
            getByName("androidTest").java.srcDir("src/roonBridgeAndroidTest/java")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }

// Use the same HiPhi cover mark as the iPhone and Qt hosts.
abstract class AppIcon : Sync() {
    @get:OutputDirectory abstract val resDir: DirectoryProperty
}
val appIcon = tasks.register<AppIcon>("hiphiIcon") {
    from("../../apple_music_ios/Xcode/AppleMusicIOSCompanionHost/Assets.xcassets/AppIcon.appiconset/AppIcon1024.png") {
        into("drawable-nodpi")
        rename { "hiphi.png" }
    }
    into(resDir)
}
androidComponents.onVariants { variant ->
    variant.sources.res!!.addGeneratedSourceDirectory(appIcon, AppIcon::resDir)
}

dependencies {
    implementation(project(":engine"))
    if (personalRoonBridge) implementation(project(":roonpackager"))
    implementation(platform("androidx.compose:compose-bom:2025.06.01"))
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.1")
    implementation("androidx.window:window:1.4.0")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")
    implementation("com.google.mlkit:genai-prompt:1.0.0")
    implementation("com.google.ai.edge.litertlm:litertlm-android:0.21.0")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
    androidTestImplementation("androidx.test:runner:1.7.0")
    // Older Espresso uses InputManager.getInstance(), removed on Android 16.
    androidTestImplementation("androidx.test.espresso:espresso-core:3.7.0")
    androidTestImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("androidx.window:window-testing:1.4.0")
    androidTestImplementation(platform("androidx.compose:compose-bom:2025.06.01"))
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
}
