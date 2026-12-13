import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// 웹 클라이언트 빌드 결과 → assets 루트 (WebViewAssetLoader: https://appassets.androidplatform.net/assets/index.html)
val webDist = rootProject.file("../../client/dist")
val webAssetsDir = layout.buildDirectory.dir("generated/taildeskWeb")

// 안드로이드 에이전트(이 폰 원격 허용) Rust 공유 라이브러리 → jniLibs (crates/agent-android/build-android.sh)
val rustAgentScript = rootProject.file("../../crates/agent-android/build-android.sh")
val rustJniLibsDir = layout.buildDirectory.dir("generated/rustJniLibs")

// 서명 키: 저장소 밖의 속성 파일 (기본 ~/.android/taildesk-release.properties, build.sh 가 처음에 만든다).
// 없으면 안드로이드 디버그 키로 서명한다.
val signingProps = Properties().apply {
    val path = System.getenv("TAILDESK_ANDROID_SIGNING")
        ?: "${System.getProperty("user.home")}/.android/taildesk-release.properties"
    val f = file(path)
    if (f.isFile) f.inputStream().use { load(it) }
}

android {
    namespace = "com.tndnjstl.taildesk"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.tndnjstl.taildesk.client"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    signingConfigs {
        if (signingProps.getProperty("storeFile") != null) {
            create("release") {
                storeFile = file(signingProps.getProperty("storeFile"))
                storePassword = signingProps.getProperty("storePassword")
                keyAlias = signingProps.getProperty("keyAlias")
                keyPassword = signingProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        buildConfig = true
    }

    sourceSets["main"].assets.srcDir(webAssetsDir)
    sourceSets["main"].jniLibs.srcDir(rustJniLibsDir)

    lint {
        checkReleaseBuilds = false
        abortOnError = false
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
    }
}

val copyWebClient by tasks.registering(Sync::class) {
    description = "client/dist 를 assets 로 복사"
    from(webDist)
    into(webAssetsDir)
}
// cargo 가 바뀐 것만 다시 빌드하므로 매번 부른다. TAILDESK_SKIP_RUST=1 이면 이미 만든 .so 를 그대로 쓴다.
val buildRustAgent by tasks.registering(Exec::class) {
    description = "crates/agent-android → libtaildesk_agent.so (arm64-v8a)"
    val outDir = rustJniLibsDir.get().asFile
    onlyIf { System.getenv("TAILDESK_SKIP_RUST") != "1" }
    commandLine("bash", rustAgentScript.absolutePath, outDir.absolutePath)
    outputs.upToDateWhen { false }
}
tasks.named("preBuild") { dependsOn(copyWebClient, buildRustAgent) }

dependencies {
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("androidx.core:core:1.9.0")
}
