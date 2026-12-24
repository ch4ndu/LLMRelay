package app.agentpane.mobile

import android.app.Activity
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import io.ktor.client.HttpClient
import io.ktor.client.engine.okhttp.OkHttp
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.InetAddress
import java.net.Proxy
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLPeerUnverifiedException
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import okhttp3.ConnectionPool
import okhttp3.CookieJar
import okhttp3.Interceptor
import okhttp3.Protocol
import okhttp3.Response

class AndroidPlatform(activity: Activity, askForAlerts: () -> Unit) : MobilePlatform() {
    internal override val alerts = AndroidAlerts(activity, askForAlerts)
    internal override val scanner: Scanner = AndroidScanner(activity, foreground)
    internal override val storage: SecureStorage = PhoneStorage(activity.applicationContext)
    internal override val transport: PinnedTransport = LanTransport(activity.applicationContext)
}

internal fun androidBackground(context: Context) = BackgroundReader(
    PhoneStorage(context.applicationContext), LanTransport(context.applicationContext),
)

private const val KEY_ALIAS = "app.agentpane.mobile.phone.v1"
private const val IV_BYTES = 12

// Activity recreation can briefly leave two storage instances alive.
private val storageLock = Any()

private class PhoneStorage(context: Context) : SecureStorage {
    private val file by lazy { File(checkNotNull(context.noBackupFilesDir), "phone.v1") }

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun generateKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
        )
        return generator.generateKey()
    }

    override suspend fun load(): PhoneState = withContext(Dispatchers.IO) {
        synchronized(storageLock) {
            val store = keyStore()
            val bytes = try {
                Files.readAllBytes(file.toPath())
            } catch (missing: NoSuchFileException) {
                if (store.containsAlias(KEY_ALIAS)) throw missing
                return@synchronized PhoneState()
            }
            val key = checkNotNull(store.getKey(KEY_ALIAS, null) as? SecretKey)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, bytes, 0, IV_BYTES))
            val plaintext = cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES)
            requestJson.decodeFromString<PhoneState>(plaintext.decodeToString(throwOnInvalidSequence = true))
        }
    }

    override suspend fun save(state: PhoneState): Unit = withContext(Dispatchers.IO) {
        synchronized(storageLock) {
            val store = keyStore()
            val key = store.getKey(KEY_ALIAS, null) as? SecretKey ?: run {
                check(Files.notExists(file.toPath()) && !store.containsAlias(KEY_ALIAS))
                generateKey()
            }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key)
            check(cipher.iv.size == IV_BYTES)
            val encrypted = cipher.doFinal(requestJson.encodeToString(state).encodeToByteArray())
            val pending = File(file.parentFile, "phone.v1.new")
            FileOutputStream(pending).use {
                it.write(cipher.iv)
                it.write(encrypted)
                it.fd.sync()
            }
            Files.move(
                pending.toPath(), file.toPath(),
                StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING
            )
        }
    }
}

private class LeafTrust(private val endpoint: Endpoint) : X509TrustManager {
    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()

    override fun checkClientTrusted(chain: Array<out X509Certificate>, authType: String) {
        throw CertificateException()
    }

    override fun checkServerTrusted(chain: Array<out X509Certificate>, authType: String) {
        val leaf = chain.firstOrNull() ?: throw CertificateException()
        if (!accepts(leaf, endpoint.address)) throw CertificateException()
    }

    fun accepts(leaf: X509Certificate, peer: String): Boolean {
        val addresses = leaf.subjectAlternativeNames.orEmpty().mapNotNull {
            if (it.firstOrNull() == 7) it.getOrNull(1) as? String else null
        }
        val fingerprint = MessageDigest.getInstance("SHA-256").digest(leaf.encoded).toHexString()
        return endpoint.accepts(
            peer, fingerprint, addresses, leaf.notBefore.time, leaf.notAfter.time, System.currentTimeMillis()
        )
    }
}

private const val MAX_REPLY = 256L * 1024

private class LanTransport(private val context: Context) : PinnedTransport {
    override fun open(endpoint: Endpoint): HttpClient {
        val trust = LeafTrust(endpoint)
        val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
        return HttpClient(OkHttp) {
            followRedirects = false
            engine {
                config {
                    sslSocketFactory(tls.socketFactory, trust)
                    protocols(listOf(Protocol.HTTP_1_1))
                    connectionPool(ConnectionPool())
                    proxy(Proxy.NO_PROXY)
                    cookieJar(CookieJar.NO_COOKIES)
                    cache(null)
                    followRedirects(false)
                    followSslRedirects(false)
                    retryOnConnectionFailure(false)
                    callTimeout(15, TimeUnit.SECONDS)
                    connectTimeout(5, TimeUnit.SECONDS)
                    addInterceptor { chain ->
                        try {
                            send(chain, endpoint)
                        } catch (denied: SecurityException) {
                            throw IOException("Check local network access.", denied)
                        } catch (invalid: CertificateException) {
                            throw IOException("Cannot verify the Mac.", invalid)
                        }
                    }
                    addNetworkInterceptor { chain -> exchange(chain, endpoint, trust) }
                }
            }
        }
    }

    private fun send(chain: Interceptor.Chain, endpoint: Endpoint): Response {
        val request = chain.request()
        val url = request.url
        val size = request.body?.contentLength() ?: 0L
        if (!url.isHttps || url.host != endpoint.address || url.port != endpoint.port ||
            url.username.isNotEmpty() || url.password.isNotEmpty() || url.query != null ||
            url.fragment != null || url.encodedPath !in mobilePaths || request.method != "POST" ||
            size !in 1L..16384L
        ) throw IOException("Invalid mobile request")
        requireLan(endpoint, null)
        return chain.proceed(request.newBuilder().header("Accept-Encoding", "identity").build())
    }

    private fun requireLan(endpoint: Endpoint, local: InetAddress?) {
        val manager = context.getSystemService(ConnectivityManager::class.java) ?: throw IOException()
        val network = manager.activeNetwork ?: throw IOException()
        val capabilities = manager.getNetworkCapabilities(network) ?: throw IOException()
        val links = manager.getLinkProperties(network) ?: throw IOException()
        val peer = InetAddress.getByName(endpoint.address)
        val route = links.routes.filter { it.matches(peer) }.maxByOrNull { it.destination.prefixLength }
        if (!capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) ||
            !(capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) ||
            links.httpProxy != null || manager.defaultProxy != null ||
            route == null || route.destination.prefixLength == 0 || route.gateway?.isAnyLocalAddress == false ||
            links.linkAddresses.any { it.address == peer } ||
            (local != null && links.linkAddresses.none { it.address == local })
        ) throw IOException("Connect to the same local network as the Mac.")
    }

    // Network interceptors run after TLS and before headers, including on pooled connections.
    private fun exchange(chain: Interceptor.Chain, endpoint: Endpoint, trust: LeafTrust): Response {
        val connection = chain.connection() ?: throw IOException()
        val socket = connection.socket() as? SSLSocket ?: throw SSLPeerUnverifiedException("TLS required")
        val leaf = socket.session.peerCertificates.firstOrNull() as? X509Certificate
        val authority = if (endpoint.port == 443) endpoint.address else "${endpoint.address}:${endpoint.port}"
        if (connection.route().proxy.type() != Proxy.Type.DIRECT || socket.port != endpoint.port ||
            chain.request().headers.values("Host") != listOf(authority) ||
            leaf == null || !trust.accepts(leaf, socket.inetAddress.hostAddress.orEmpty())
        ) throw SSLPeerUnverifiedException("Mac identity mismatch")
        requireLan(endpoint, socket.localAddress)
        val response = chain.proceed(chain.request())
        try {
            val body = response.body ?: throw IOException()
            if (response.code in 300..399 || response.header("Content-Encoding")?.equals("identity", true) == false ||
                body.contentLength() > MAX_REPLY || body.source().request(MAX_REPLY + 1)
            ) throw IOException("Invalid mobile response")
            // OkHttp can follow a 503 with Retry-After: 0 even with connection retries disabled.
            return if (response.code == 503) response.newBuilder().removeHeader("Retry-After").build() else response
        } catch (failure: Exception) {
            response.close()
            throw failure
        }
    }
}
