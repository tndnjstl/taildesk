import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// 웹 클라이언트 빌드 결과 → assets 루트 (WebViewAssetLoader: https://appassets.androidplatform.net/assets/index.html)
val webDist = rootProject.file("../../client/dist")
val webAssetsDir = layout.buildDirectory.dir("generated/taildeskWeb")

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
tasks.named("preBuild") { dependsOn(copyWebClient) }

dependencies {
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("androidx.core:core:1.9.0")
}
