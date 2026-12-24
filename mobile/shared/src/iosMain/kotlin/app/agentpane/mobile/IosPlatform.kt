@file:OptIn(
    kotlinx.cinterop.ExperimentalForeignApi::class,
    kotlinx.cinterop.BetaInteropApi::class,
    ExperimentalUnsignedTypes::class,
)

package app.agentpane.mobile

import io.ktor.client.HttpClient
import io.ktor.client.engine.darwin.Darwin
import io.ktor.client.plugins.HttpSend
import io.ktor.client.plugins.plugin
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.URLProtocol
import kotlinx.cinterop.*
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import platform.CFNetwork.*
import platform.CoreFoundation.*
import platform.CoreCrypto.CC_SHA256
import platform.Foundation.*
import platform.Security.*
import platform.SystemConfiguration.*
import platform.darwin.dispatch_async
import platform.darwin.dispatch_queue_create
import platform.darwin.freeifaddrs
import platform.darwin.getifaddrs
import platform.darwin.ifaddrs
import platform.darwin.inet_pton
import platform.posix.*
import kotlin.time.Clock
import kotlin.time.Instant

class IosPlatform(host: IosInboxHost) : MobilePlatform() {
    internal override val alerts = IosAlerts(host)
    fun refreshAlerts() = alerts.start()
    fun stopAlertRefresh() = alerts.stop()
    fun backgroundRefresh(finished: (Boolean) -> Unit) = alerts.background(finished)
    fun expireRefresh() = alerts.expire()
    internal override val scanner: Scanner = IosScanner(foreground)
    internal override val storage: SecureStorage = KeychainStorage()
    internal override val transport: PinnedTransport = PinnedTransport(::pinnedClient)
}

internal fun iosBackground() = BackgroundReader(KeychainStorage(), PinnedTransport(::pinnedClient))

private fun pinnedClient(endpoint: Endpoint): HttpClient {
    val selected = MutableStateFlow<WifiRoute?>(null)
    val trustQueue = dispatch_queue_create("app.agentpane.mobile.trust", null)
    val client = HttpClient(Darwin) {
        followRedirects = false
        engine {
            configureSession {
                allowsCellularAccess = false
                connectionProxyDictionary = mapOf<Any?, Any>(
                    "HTTPEnable" to false,
                    "HTTPSEnable" to false,
                    "SOCKSEnable" to false,
                    "ProxyAutoConfigEnable" to false,
                    "ProxyAutoDiscoveryEnable" to false,
                )
                URLCredentialStorage = null
                URLCache = null
                HTTPCookieStorage = null
                HTTPShouldSetCookies = false
                timeoutIntervalForRequest = 10.0
                timeoutIntervalForResource = 15.0
            }
            configureRequest {
                setAllowsCellularAccess(false)
                setCachePolicy(NSURLRequestReloadIgnoringLocalCacheData)
                setHTTPShouldHandleCookies(false)
            }
            handleChallenge { _, _, challenge, complete ->
                dispatch_async(trustQueue) {
                    val space = challenge.protectionSpace
                    val trust = space.serverTrust
                    val accepted = trust != null &&
                        space.authenticationMethod == NSURLAuthenticationMethodServerTrust &&
                        space.proxyType == null && space.protocol == "https" &&
                        space.host == endpoint.address && space.port == endpoint.port.toLong() &&
                        challenge.previousFailureCount == 0L &&
                        runCatching {
                            endpoint.authenticates(trust) && endpoint.directRoute() == selected.value
                        }.getOrDefault(false)
                    if (accepted) {
                        complete(NSURLSessionAuthChallengeUseCredential, NSURLCredential.create(trust = trust))
                    } else {
                        complete(NSURLSessionAuthChallengeCancelAuthenticationChallenge, null)
                    }
                }
            }
        }
    }
    client.plugin(HttpSend).intercept { request ->
        val url = request.url.build()
        require(request.method == HttpMethod.Post && url.protocol == URLProtocol.HTTPS)
        require(url.host == endpoint.address && url.port == endpoint.port)
        require(url.user == null && url.password == null && url.encodedQuery.isEmpty() && !url.trailingQuery)
        require(url.fragment.isEmpty() && url.encodedPath in mobilePaths)
        require(HttpHeaders.Host !in request.headers && HttpHeaders.Cookie !in request.headers)
        require(HttpHeaders.ProxyAuthorization !in request.headers)
        val route = withContext(Dispatchers.Default) { endpoint.directRoute() }
        check(selected.compareAndSet(null, route) || selected.value == route) {
            "The Wi-Fi connection changed. Reconnect to your Mac."
        }
        execute(request)
    }
    return client
}

private data class WifiRoute(val index: UInt, val address: UInt, val mask: UInt)

// These are route snapshots. URLSession does not expose its own socket here.
private fun Endpoint.directRoute(): WifiRoute = memScoped {
    check(isLanAddress(address) && usesNoProxy())
    val peer = alloc<sockaddr_in>()
    memset(peer.ptr, 0, sizeOf<sockaddr_in>().convert())
    peer.sin_len = sizeOf<sockaddr_in>().convert()
    peer.sin_family = AF_INET.convert()
    // Both supported arm64 targets are little-endian.
    peer.sin_port = ((port shl 8) or (port ushr 8)).toUShort()
    check(inet_pton(AF_INET, address, peer.sin_addr.ptr) == 1)
    val flags = alloc<UIntVar>()
    checkNotNull(SCNetworkReachabilityCreateWithAddress(null, peer.ptr.reinterpret())).useOwned {
        check(SCNetworkReachabilityGetFlags(it, flags.ptr))
    }
    val required = kSCNetworkReachabilityFlagsReachable.toUInt() or kSCNetworkReachabilityFlagsIsDirect.toUInt()
    val blocked = kSCNetworkReachabilityFlagsIsLocalAddress.toUInt() or
        kSCNetworkReachabilityFlagsIsWWAN.toUInt() or kSCNetworkReachabilityFlagsConnectionRequired.toUInt()
    check((flags.value and required) == required && (flags.value and blocked) == 0u)

    val source = selectedSource(peer)
    val target = peer.sin_addr.s_addr
    val interfaces = alloc<CPointerVar<ifaddrs>>()
    check(getifaddrs(interfaces.ptr) == 0)
    val head = checkNotNull(interfaces.value)
    try {
        var route: WifiRoute? = null
        var current: CPointer<ifaddrs>? = head
        while (current != null) {
            val entry = current.pointed
            current = entry.ifa_next
            val socketAddress = entry.ifa_addr ?: continue
            if (socketAddress.pointed.sa_family.toInt() != AF_INET) continue
            val local = socketAddress.reinterpret<sockaddr_in>().pointed.sin_addr.s_addr
            check(local != target)
            val state = entry.ifa_flags.toInt()
            if (state and IFF_UP.toInt() == 0) continue
            val name = checkNotNull(entry.ifa_name).toKString()
            check(!name.startsWith("utun") && !name.startsWith("ipsec") && !name.startsWith("ppp"))
            if (local != source) continue
            check(route == null && name == "en0" && (state and IFF_RUNNING.toInt()) != 0)
            check((state and (IFF_LOOPBACK.toInt() or IFF_POINTOPOINT.toInt())) == 0)
            val mask = checkNotNull(entry.ifa_netmask).reinterpret<sockaddr_in>().pointed.sin_addr.s_addr
            val network = local and mask
            val broadcast = network or mask.inv()
            check(mask != 0u && (target and mask) == network && target != network && target != broadcast)
            val index = if_nametoindex(name)
            check(index != 0u)
            route = WifiRoute(index, local, mask)
        }
        checkNotNull(route)
    } finally {
        freeifaddrs(head)
    }
}

// A datagram connect selects a source without sending a payload to the Mac.
private fun selectedSource(peer: sockaddr_in): UInt = memScoped {
    val descriptor = socket(AF_INET, SOCK_DGRAM, 0)
    check(descriptor >= 0)
    try {
        check(connect(descriptor, peer.ptr.reinterpret(), sizeOf<sockaddr_in>().convert()) == 0)
        val local = alloc<sockaddr_in>()
        val length = alloc<socklen_tVar> { value = sizeOf<sockaddr_in>().convert() }
        check(getsockname(descriptor, local.ptr.reinterpret(), length.ptr) == 0)
        check(length.value.toLong() == sizeOf<sockaddr_in>() && local.sin_family.toInt() == AF_INET)
        local.sin_addr.s_addr
    } finally {
        close(descriptor)
    }
}

private fun Endpoint.usesNoProxy(): Boolean {
    val settings = CFNetworkCopySystemProxySettings() ?: return false
    return settings.useOwned {
        cfString("https://$address:$port/").useOwned { text ->
            checkNotNull(CFURLCreateWithString(null, text, null)).useOwned { url ->
                checkNotNull(CFNetworkCopyProxiesForURL(url, settings)).useOwned { proxies ->
                    if (CFArrayGetCount(proxies) != 1L) return false
                    val proxy: CFDictionaryRef = checkNotNull(CFArrayGetValueAtIndex(proxies, 0)).reinterpret()
                    val type = CFDictionaryGetValue(proxy, kCFProxyTypeKey) ?: return false
                    if (CFGetTypeID(type) != CFStringGetTypeID()) return false
                    val actual: CFStringRef = type.reinterpret()
                    val direct = kCFProxyTypeNone ?: return false
                    val length = CFStringGetLength(direct)
                    length > 0 && CFStringGetLength(actual) == length && (0L until length).all { index ->
                        CFStringGetCharacterAtIndex(actual, index) == CFStringGetCharacterAtIndex(direct, index)
                    }
                }
            }
        }
    }
}


private fun Endpoint.authenticates(trust: SecTrustRef): Boolean {
    val leaf = SecTrustGetCertificateAtIndex(trust, 0) ?: return false
    val der = SecCertificateCopyData(leaf)?.useOwned { it.bytes() } ?: return false
    val digest = UByteArray(32)
    der.usePinned { input ->
        digest.usePinned { output ->
            checkNotNull(CC_SHA256(input.addressOf(0), der.size.toUInt(), output.addressOf(0)))
        }
    }
    if (digest.asByteArray().toHexString() != fingerprint || !matchesLeaf(der)) return false

    // Trust only this leaf, even when another chain would pass system validation.
    return cfString(address).useOwned { host ->
        checkNotNull(SecPolicyCreateSSL(true, host)).useOwned { policy ->
            checkNotNull(CFArrayCreateMutable(null, 1, null)).useOwned { anchors ->
                CFArrayAppendValue(anchors, leaf)
                SecTrustSetNetworkFetchAllowed(trust, false) == errSecSuccess &&
                    SecTrustSetPolicies(trust, policy) == errSecSuccess &&
                    SecTrustSetAnchorCertificates(trust, anchors) == errSecSuccess &&
                    SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess &&
                    SecTrustEvaluateWithError(trust, null)
            }
        }
    }
}

// Check the pinned anchor itself independently of system anchor exemptions
// and hostname matching rules. Only an iPAddress SAN can identify the Mac.
private fun Endpoint.matchesLeaf(der: ByteArray): Boolean {
    val certificate = DerFields(der).read(0x30)
    val fields = DerFields(certificate).read(0x30)
    val tbs = DerFields(fields)
    if (tbs.tag == 0xa0) tbs.read(0xa0)
    tbs.read(0x02) // serial number
    tbs.read(0x30) // signature algorithm
    tbs.read(0x30) // issuer
    val validity = DerFields(tbs.read(0x30))
    if (Clock.System.now() !in validity.time()..validity.time()) return false
    tbs.read(0x30) // subject
    tbs.read(0x30) // subject public key
    if (tbs.tag == 0x81) tbs.read(0x81)
    if (tbs.tag == 0x82) tbs.read(0x82)
    val extensions = DerFields(DerFields(tbs.read(0xa3)).read(0x30))
    val ip = address.split('.').map { it.toInt().toByte() }.toByteArray()
    while (extensions.hasNext) {
        val extension = DerFields(extensions.read(0x30))
        if (!extension.read(0x06).contentEquals(byteArrayOf(0x55, 0x1d, 0x11))) continue // 2.5.29.17
        if (extension.tag == 0x01) extension.read(0x01) // optional critical flag
        val names = DerFields(DerFields(extension.read(0x04)).read(0x30))
        while (names.hasNext) {
            val type = names.tag
            val value = names.read(type)
            if (type == 0x87 && value.contentEquals(ip)) return true
        }
        return false
    }
    return false
}

private class DerFields(private val bytes: ByteArray) {
    private var offset = 0
    val hasNext: Boolean get() = offset < bytes.size
    val tag: Int get() = bytes[offset].toInt() and 0xff

    private fun next(): Int = bytes[offset++].toInt() and 0xff

    fun read(expected: Int): ByteArray {
        require(next() == expected)
        val size = when (val length = next()) {
            in 0..127 -> length
            0x81 -> next()
            0x82 -> next() * 256 + next()
            else -> error("Invalid certificate")
        }
        val start = offset
        offset += size
        return bytes.copyOfRange(start, offset)
    }

    fun time(): Instant {
        val value = when (tag) {
            0x17 -> {
                val utc = read(0x17).decodeToString()
                (if (utc.first() < '5') "20" else "19") + utc
            }
            0x18 -> read(0x18).decodeToString()
            else -> error("Invalid certificate date")
        }
        require(value.length == 15 && value.last() == 'Z')
        return Instant.parse(
            "${value.take(4)}-${value.substring(4, 6)}-${value.substring(6, 8)}T" +
                "${value.substring(8, 10)}:${value.substring(10, 12)}:${value.substring(12)}",
        )
    }
}

private class KeychainStorage : SecureStorage {
    private val lock = Mutex()
    private var loaded = false

    override suspend fun load(): PhoneState = withContext(Dispatchers.Default) {
        lock.withLock {
            loaded = false
            val state = withItem { item ->
                CFDictionarySetValue(item, kSecReturnData, kCFBooleanTrue)
                memScoped {
                    val result = alloc<CFTypeRefVar>()
                    when (SecItemCopyMatching(item, result.ptr)) {
                        errSecItemNotFound -> PhoneState()
                        errSecSuccess -> {
                            val data = checkNotNull(result.value).useOwned {
                                check(CFGetTypeID(it) == CFDataGetTypeID())
                                val response: CFDataRef = it.reinterpret()
                                response.bytes()
                            }
                            try {
                                requestJson.decodeFromString<PhoneState>(data.decodeToString(throwOnInvalidSequence = true))
                            } catch (_: IllegalArgumentException) {
                                error("Could not read the saved connection.")
                            }
                        }
                        else -> error("Could not read the saved connection.")
                    }
                }
            }
            loaded = true
            state
        }
    }

    override suspend fun save(state: PhoneState) = withContext(Dispatchers.Default) {
        lock.withLock {
            check(loaded)
            val bytes = requestJson.encodeToString(state).encodeToByteArray()
            val data = bytes.usePinned { CFDataCreate(null, it.addressOf(0).reinterpret(), bytes.size.toLong()) }
            checkNotNull(data).useOwned { value ->
                withItem { item ->
                    // Update in place so a failed write never deletes the last receipt.
                    val status = dictionary { attributes ->
                        CFDictionarySetValue(attributes, kSecValueData, value)
                        CFDictionarySetValue(attributes, kSecAttrAccessible, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly)
                        SecItemUpdate(item, attributes)
                    }
                    val saved = if (status == errSecItemNotFound) {
                        CFDictionarySetValue(item, kSecValueData, value)
                        CFDictionarySetValue(item, kSecAttrAccessible, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly)
                        SecItemAdd(item, null)
                    } else {
                        status
                    }
                    check(saved == errSecSuccess) { "Check your iPhone passcode and try again." }
                }
            }
        }
    }

    private fun <T> withItem(block: (CFMutableDictionaryRef) -> T): T =
        cfString("app.agentpane.mobile").useOwned { service ->
            cfString("phone-state-v1").useOwned { account ->
                dictionary { item ->
                    CFDictionarySetValue(item, kSecClass, kSecClassGenericPassword)
                    CFDictionarySetValue(item, kSecAttrService, service)
                    CFDictionarySetValue(item, kSecAttrAccount, account)
                    CFDictionarySetValue(item, kSecAttrSynchronizable, kCFBooleanFalse)
                    block(item)
                }
            }
        }

    // The enclosing scopes own all keys and values through the synchronous call.
    private fun <T> dictionary(block: (CFMutableDictionaryRef) -> T): T =
        checkNotNull(CFDictionaryCreateMutable(null, 0, null, null)).useOwned(block)
}

private fun cfString(text: String) = checkNotNull(CFStringCreateWithCString(null, text, kCFStringEncodingUTF8))

private fun CFDataRef.bytes(): ByteArray {
    val size = CFDataGetLength(this)
    require(size in 1..Int.MAX_VALUE.toLong())
    return checkNotNull(CFDataGetBytePtr(this)).readBytes(size.toInt())
}

private inline fun <P : CPointed, T> CPointer<P>.useOwned(block: (CPointer<P>) -> T): T =
    try {
        block(this)
    } finally {
        CFRelease(this)
    }
