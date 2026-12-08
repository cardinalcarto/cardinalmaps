import java.util.Base64
import java.util.Properties
import java.io.FileInputStream

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Every Android build names its store flavor (see `productFlavors` below):
// `flutter run --flavor play`, `flutter build apk --profile --flavor play`.
//
// For a test install beside the real app, with its own data:
// `flutter build apk --profile --flavor play --android-project-arg=cardinalAppIdSuffix=.offlinetest`
// installs as com.cardinalcarto.cardinal.offlinetest (the sideload flavor's
// as com.cardinalcarto.cardinal.offlinetest.direct). Without it, the build is unchanged.
val appIdSuffix = (project.findProperty("cardinalAppIdSuffix") as String?) ?: ""

// The build's Dart defines (`--dart-define-from-file=dart_defines.json`), as Flutter
// hands them to Gradle: base64, comma-separated `NAME=value`s.
val dartDefines: Map<String, String> =
    ((project.findProperty("dart-defines") as String?) ?: "")
        .split(",")
        .filter { it.isNotEmpty() }
        .map { String(Base64.getDecoder().decode(it)) }
        .associate { it.substringBefore("=") to it.substringAfter("=", "") }

val keystoreProperties = Properties()
val keystorePropertiesFile = rootProject.file("key.properties")
if (keystorePropertiesFile.exists()) {
    FileInputStream(keystorePropertiesFile).use { keystoreProperties.load(it) }
}


// CI supplies signing credentials through the environment; local builds retain key.properties.
fun signingProperty(property: String, environment: String): String? =
    System.getenv(environment) ?: keystoreProperties.getProperty(property)

android {
    namespace = "com.cardinalcarto.cardinal"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "com.cardinalcarto.cardinal" + appIdSuffix
        // The launcher label says which install is which.
        manifestPlaceholders["appLabel"] = "Cardinal Maps" + appIdSuffix
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName

        // The sparkle native library is only built for 64-bit ABIs. The Flutter
        // Gradle plugin has already set its own ABIs (armeabi-v7a included) by the
        // time this runs, so they are replaced, not added to.
        ndk {
            abiFilters.clear()
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    // Where purchases go (`lib/premium/revenuecat.dart` reads the flavor as `appFlavor`).
    // Each is its own app ID, so each has its own RevenueCat app; the suffix goes after
    // any cardinalAppIdSuffix (com.cardinalcarto.cardinal.offlinetest.direct). The
    // launcher label is the same for both.
    flavorDimensions += "store"
    productFlavors {
        // Google Play, as com.cardinalcarto.cardinal: Play Billing through RevenueCat.
        create("play") { dimension = "store" }
        // APKs installed directly (GitHub releases, Obtainium), as
        // com.cardinalcarto.cardinal.direct: Stripe through RevenueCat Web Billing, by
        // redemption link (docs/premium.md). Its manifest takes the links' scheme
        // from the same define Dart reads; without one, a scheme nothing links to.
        create("sideload") {
            dimension = "store"
            applicationIdSuffix = ".direct"
            manifestPlaceholders["redemptionScheme"] =
                dartDefines["CARDINAL_REVENUECAT_SIDELOAD_SCHEME"]
                    ?.takeIf { it.isNotEmpty() } ?: "cardinal-no-redemption"
        }
    }

    signingConfigs {
        create("release") {
            keyAlias = signingProperty("keyAlias", "ANDROID_KEY_ALIAS")
            keyPassword = signingProperty("keyPassword", "ANDROID_KEY_PASSWORD")
            storeFile = signingProperty("storeFile", "ANDROID_KEYSTORE_PATH")?.let { file(it) }
            storePassword = signingProperty("storePassword", "ANDROID_STORE_PASSWORD")
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.getByName("release")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

dependencies {
    // NotificationCompat, ServiceCompat and LocationManagerCompat for navigation's service
    // and fixes; the version the app's plugins already bring in.
    implementation("androidx.core:core-ktx:1.17.0")
    // Android Auto: the car app library's templates and navigation (CardinalCarAppService).
    implementation("androidx.car.app:app:1.7.0")
    implementation("androidx.car.app:app-projected:1.7.0")
}
