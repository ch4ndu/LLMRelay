plugins {
    alias(libs.plugins.android.app)
    alias(libs.plugins.compiler)
}

android {
    namespace = "app.agentpane.mobile"
    compileSdk = 37
    sourceSets.getByName("main").assets.srcDir(rootProject.file("branding"))
    defaultConfig {
        applicationId = "app.agentpane.mobile"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "1.0"
    }
    buildTypes {
        getByName("release") {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
        create("devRelease") {
            initWith(getByName("release"))
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    buildFeatures { compose = true }
}

dependencies {
    implementation(project(":shared"))
    implementation(libs.activity)
    implementation(libs.runtime)
}
