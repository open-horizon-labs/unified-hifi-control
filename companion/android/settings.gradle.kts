pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
    plugins {
        id("com.android.application") version "8.13.2"
        id("com.android.library") version "8.13.2"
        id("org.jetbrains.kotlin.android") version "2.3.21"
        id("org.jetbrains.kotlin.plugin.compose") version "2.3.21"
    }
}

rootProject.name = "HiPhiDJ"
include(":app", ":engine")
project(":engine").projectDir = file("../../crates/phone/android")
if (providers.gradleProperty("personalRoonBridge").orNull == "true") {
    include(":endpoint", ":roonpackager")
}
