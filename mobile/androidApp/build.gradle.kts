plugins {
    alias(libs.plugins.android.app)
    alias(libs.plugins.compiler)
}

android {
    namespace = "app.agentpane.mobile"
    compileSdk = 37
    defaultConfig {
        applicationId = "app.agentpane.mobile"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "1.0"
    }
    buildFeatures { compose = true }
}

dependencies {
    implementation(project(":shared"))
    implementation(libs.activity)
    implementation(libs.runtime)
}
