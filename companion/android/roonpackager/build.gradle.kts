import com.android.build.api.variant.BuiltArtifactsLoader
import java.io.OutputStream
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.HexFormat
import javax.inject.Inject

plugins { id("com.android.library") }

android {
    namespace = "com.openhorizonlabs.hiphi.dj.roonpackager"
    compileSdk = 36
    defaultConfig { minSdk = 26 }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

val revision = "474f81008bd44e6cf46c840406831b0ac74b3f92"
val endpointShell by configurations.creating {
    isCanBeConsumed = false
    isTransitive = false
}
val packagerSource by configurations.creating {
    isCanBeConsumed = false
    isTransitive = false
}

repositories {
    google()
    mavenCentral()
    // Treat the pinned ZIP as a Gradle artifact so --offline can reuse it.
    exclusiveContent {
        forRepository {
            ivy {
                url = uri("https://codeload.github.com/muness/android-roon-bridge-packager/zip/")
                patternLayout { artifact("[revision]") }
                metadataSources { artifact() }
            }
        }
        filter { includeModule("io.github.muness", "android-roon-bridge-packager") }
    }
}

dependencies {
    endpointShell(project(path = ":endpoint", configuration = "shell"))
    packagerSource("io.github.muness:android-roon-bridge-packager:$revision@zip")
    implementation("org.apache.commons:commons-compress:1.27.1")
    implementation("org.tukaani:xz:1.10")
    implementation("com.android.tools.build:apksig:8.9.2")
    api("com.google.code.gson:gson:2.11.0") // Catalogue.gson() returns Gson.
}

abstract class ExtractPackager : DefaultTask() {
    @get:InputFile abstract val archive: RegularFileProperty
    @get:InputDirectory abstract val shellDir: DirectoryProperty
    @get:Internal abstract val loader: Property<BuiltArtifactsLoader>
    @get:OutputDirectory abstract val javaDir: DirectoryProperty
    @get:OutputDirectory abstract val assetsDir: DirectoryProperty
    @get:Inject abstract val archives: ArchiveOperations
    @get:Inject abstract val files: FileSystemOperations

    private fun sha256(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        DigestInputStream(file.inputStream(), digest).use { it.copyTo(OutputStream.nullOutputStream()) }
        return HexFormat.of().formatHex(digest.digest())
    }

    @TaskAction
    fun extract() {
        val zip = archive.get().asFile
        check(sha256(zip) == "3646f388672cdef4018603d7e01adfd5f6ad8ccb94a5bac2ab5a631f4ae78c9c") {
            "Unexpected Roon packager source ZIP SHA-256"
        }
        val shell = checkNotNull(loader.get().load(shellDir.get())).elements.single()

        val source = archives.zipTree(zip)
        files.sync {
            from(source)
            include("*/android/app/src/main/java/io/github/muness/roonpackager/core/*.java")
            includeEmptyDirs = false
            eachFile { path = path.substringAfter("/java/") }
            into(javaDir)
        }
        files.sync {
            from(source)
            include("*/LICENSE", "*/LICENSING.md", "*/NOTICE.md", "*/android/app/src/main/assets/catalogue.json")
            include("*/android/app/src/main/assets/licenses/*-LICENSE.txt",
                "*/android/app/src/main/assets/licenses/*-NOTICE.txt",
                "*/android/app/src/main/assets/licenses/*-COPYING.txt")
            exclude("*/android/app/src/main/assets/licenses/PROJECT-*")
            includeEmptyDirs = false
            eachFile { path = if ("/licenses/" in path) "roon-packager/licenses/$name" else "roon-packager/$name" }
            into(assetsDir)
        }
        val assets = assetsDir.get().asFile.resolve("roon-packager")
        val host = File(shell.outputFile).copyTo(assets.resolve("endpoint.apk"))
        assets.resolve("endpoint.sha256").writeText(sha256(host))
        assets.resolve("endpoint.version").writeText(checkNotNull(shell.versionName))
    }
}

val sourceZip = layout.file(packagerSource.elements.map { it.single().asFile })
val shellApkDir = layout.dir(endpointShell.elements.map { it.single().asFile })
androidComponents.onVariants { variant ->
    val extract = tasks.register<ExtractPackager>("extractPackager${variant.name.replaceFirstChar { it.uppercase() }}") {
        archive.set(sourceZip)
        shellDir.set(shellApkDir)
        loader.set(variant.artifacts.getBuiltArtifactsLoader())
    }
    variant.sources.java!!.addGeneratedSourceDirectory(extract, ExtractPackager::javaDir)
    variant.sources.assets!!.addGeneratedSourceDirectory(extract, ExtractPackager::assetsDir)
}
