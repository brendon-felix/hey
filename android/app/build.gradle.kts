import javax.inject.Inject

plugins {
    id("com.android.application") version "9.1.1"
    id("org.jetbrains.kotlin.plugin.compose") version "2.3.21"
    id("com.google.gms.google-services") version "4.6.0" apply false
}

// Push needs this private file; without it the app builds and runs with push off.
if (file("google-services.json").exists()) apply(plugin = "com.google.gms.google-services")

android {
    namespace = "dev.felixb.hey"
    compileSdk = 37

    defaultConfig {
        applicationId = "dev.felixb.hey"
        minSdk = 26
        targetSdk = 36
        versionCode = 20
        versionName = "0.3.15"
    }

    buildFeatures { compose = true }
}

val rendererDir = rootProject.layout.projectDirectory.dir("renderer")
val rendererAssets = layout.buildDirectory.dir("generated/rich-assets")
val installRenderer = tasks.register<Exec>("installRenderer") {
    workingDir(rendererDir)
    inputs.files(rendererDir.file("package.json"), rendererDir.file("package-lock.json"))
    outputs.dir(rendererDir.dir("node_modules"))
    commandLine("npm", "ci", "--no-audit", "--no-fund")
}
abstract class BundleRenderer : DefaultTask() {
    @get:Internal abstract val renderer: DirectoryProperty
    @get:InputFiles @get:PathSensitive(PathSensitivity.RELATIVE) abstract val sources: ConfigurableFileCollection
    @get:OutputDirectory abstract val assets: DirectoryProperty
    @get:Inject abstract val exec: org.gradle.process.ExecOperations

    @TaskAction fun bundle() {
        exec.exec {
            workingDir(renderer.get().asFile)
            commandLine("npm", "run", "build", "--", assets.get().dir("rich").asFile.absolutePath)
        }
    }
}
val bundleRenderer = tasks.register<BundleRenderer>("bundleRenderer") {
    dependsOn(installRenderer)
    renderer.set(rendererDir)
    sources.from(rendererDir.asFileTree.matching { exclude("node_modules/**") })
    assets.set(rendererAssets)
}
androidComponents.onVariants { variant ->
    variant.sources.assets?.addGeneratedSourceDirectory(bundleRenderer, BundleRenderer::assets)
}

dependencies {
    implementation("androidx.activity:activity-compose:1.12.4")
    implementation("androidx.compose.material3:material3:1.5.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.10.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-ktx:2.10.0")
    implementation("com.google.firebase:firebase-messaging:26.0.3")
    implementation("com.mikepenz:multiplatform-markdown-renderer-m3:0.46.0")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.9.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0")
}
