plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.chaquopy)
}

android {
    namespace = "io.github.jherobred.lodisave"
    compileSdk {
        version = release(37) {
            minorApiLevel = 2
        }
    }

    defaultConfig {
        applicationId = "io.github.jherobred.lodisave"
        minSdk = 29
        targetSdk = 36
        versionCode = 14
        versionName = "0.5.0"
        // Phones, plus x86_64 for the emulator. Each ABI carries its own copy of Python, so a quick
        // emulator build can pass -Plodi.abis=x86_64.
        ndk {
            abiFilters += providers.gradleProperty("lodi.abis").orNull?.split(',') ?: listOf("arm64-v8a", "x86_64")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // Signed with the debug key until a release key exists, so it still installs.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
    }

    // Compressed native libraries keep the download small. Python's are most of the APK.
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

kotlin {
    compilerOptions {
        optIn.add("androidx.compose.material3.ExperimentalMaterial3Api")
    }
}

// yt-dlp isn't bundled: the app downloads its official zipapp on first use and keeps it current,
// as the Windows app does. Python only has to match the build machine's version.
chaquopy {
    defaultConfig {
        version = "3.14"
    }
}

dependencies {
    implementation("com.google.mlkit:face-detection:16.1.7")
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.androidx.work.runtime)
    // Google Drive backup: Android asks the user to let LodiSave reach its own files in their Drive.
    implementation(libs.play.services.auth)
    // Small silent copies of videos for the grids, so many can play at once.
    implementation(libs.media3.transformer)
    implementation(libs.media3.effect)
    implementation(libs.onnxruntime.android)

    testImplementation(libs.junit)
    // Android's own org.json is only a stub in unit tests; this is the real one, for Looks' tokenizer.
    testImplementation(libs.json)

    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.graphics)
    implementation(libs.androidx.compose.foundation)
    implementation(libs.androidx.compose.material3)
}
