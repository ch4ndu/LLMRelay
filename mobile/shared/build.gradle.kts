plugins {
    alias(libs.plugins.multiplatform)
    alias(libs.plugins.android.library)
    alias(libs.plugins.serialization)
    alias(libs.plugins.compose)
    alias(libs.plugins.compiler)
}

kotlin {
    jvmToolchain(21)
    android {
        namespace = "app.agentpane.mobile.shared"
        compileSdk = 37
        minSdk = 26
        withHostTestBuilder {}.configure {}
    }
    listOf(iosArm64(), iosSimulatorArm64()).forEach { target ->
        target.binaries.framework {
            baseName = "AgentPaneShared"
            isStatic = true
        }
    }

    sourceSets {
        commonMain.dependencies {
            implementation(libs.runtime)
            implementation(libs.foundation)
            implementation(libs.ui)
            implementation(libs.material3)
            implementation(libs.serialization)
            implementation(libs.coroutines)
            implementation(libs.ktor.core)
        }
        androidMain.dependencies {
            implementation(libs.ktor.okhttp)
            implementation(libs.scanner)
        }
        iosMain.dependencies {
            implementation(libs.ktor.darwin)
        }
        commonTest.dependencies {
            implementation(kotlin("test"))
        }
        getByName("androidHostTest") {
            resources.srcDir(rootProject.file("../contracts/mobile/v1"))
            dependencies {
                implementation(kotlin("test-junit"))
            }
        }
    }
}
