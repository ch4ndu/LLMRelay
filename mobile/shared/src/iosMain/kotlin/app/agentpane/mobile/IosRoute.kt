@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class, kotlinx.cinterop.BetaInteropApi::class)

package app.agentpane.mobile

import kotlinx.cinterop.*
import platform.SystemConfiguration.*
import platform.darwin.freeifaddrs
import platform.darwin.getifaddrs
import platform.darwin.ifaddrs
import platform.darwin.inet_pton
import platform.posix.*

internal data class IosRoute(val index: UInt, val address: UInt, val mask: UInt)

// These are route snapshots. URLSession does not expose its own socket here.
internal fun Endpoint.directRoute(): IosRoute = memScoped {
    check(usesNoProxy())
    val vpn = route == ConnectionRoute.TAILSCALE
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
    var required = kSCNetworkReachabilityFlagsReachable.toUInt()
    var blocked = kSCNetworkReachabilityFlagsIsLocalAddress.toUInt() or kSCNetworkReachabilityFlagsConnectionRequired.toUInt()
    if (!vpn) {
        required = required or kSCNetworkReachabilityFlagsIsDirect.toUInt()
        blocked = blocked or kSCNetworkReachabilityFlagsIsWWAN.toUInt()
    }
    check((flags.value and required) == required && (flags.value and blocked) == 0u)

    val source = selectedSource(peer)
    if (vpn) {
        val expected = alloc<sockaddr_in>()
        check(inet_pton(AF_INET, requireNotNull(tailscale).phone, expected.sin_addr.ptr) == 1)
        check(source == expected.sin_addr.s_addr)
    }
    val target = peer.sin_addr.s_addr
    val interfaces = alloc<CPointerVar<ifaddrs>>()
    check(getifaddrs(interfaces.ptr) == 0)
    val head = checkNotNull(interfaces.value)
    try {
        var selected: IosRoute? = null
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
            if (!vpn) check(!name.startsWith("utun") && !name.startsWith("ipsec") && !name.startsWith("ppp"))
            if (local != source) continue
            check(selected == null && (state and IFF_RUNNING.toInt()) != 0 && (state and IFF_LOOPBACK.toInt()) == 0)
            val index = if_nametoindex(name)
            check(index != 0u)
            if (vpn) {
                // A tunnel and the approved source are observable. The VPN provider is not.
                check(Regex("utun[0-9]+").matches(name) && (state and IFF_POINTOPOINT.toInt()) != 0)
                selected = IosRoute(index, local, 0u)
                continue
            }
            check(name == "en0" && (state and IFF_POINTOPOINT.toInt()) == 0)
            val mask = checkNotNull(entry.ifa_netmask).reinterpret<sockaddr_in>().pointed.sin_addr.s_addr
            val network = local and mask
            val broadcast = network or mask.inv()
            check(mask != 0u && (target and mask) == network && target != network && target != broadcast)
            selected = IosRoute(index, local, mask)
        }
        checkNotNull(selected)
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
