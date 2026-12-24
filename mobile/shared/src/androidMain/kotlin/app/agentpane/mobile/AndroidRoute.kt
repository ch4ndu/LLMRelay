package app.agentpane.mobile

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.RouteInfo
import java.io.IOException
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicReference

internal class AndroidRoute(context: Context, private val endpoint: Endpoint) {
    private val manager = context.getSystemService(ConnectivityManager::class.java) ?: throw IOException()
    private val network = manager.activeNetwork ?: throw IOException()
    val sockets = network.socketFactory

    private data class Path(val name: String, val route: RouteInfo)
    private val selected = AtomicReference<Path?>()

    fun verify(local: InetAddress? = null) {
        if (manager.activeNetwork != network) throw IOException()
        val capabilities = manager.getNetworkCapabilities(network) ?: throw IOException()
        val links = manager.getLinkProperties(network) ?: throw IOException()
        val name = links.interfaceName ?: throw IOException()
        val peer = InetAddress.getByName(endpoint.address)
        val matches = links.routes.filter { it.matches(peer) }
        val prefix = matches.maxOfOrNull { it.destination.prefixLength } ?: throw IOException()
        val route = matches.singleOrNull { it.destination.prefixLength == prefix } ?: throw IOException()
        if (links.httpProxy != null || manager.defaultProxy != null || route.getInterface() != name ||
            prefix == 0 || route.gateway?.isAnyLocalAddress == false ||
            links.linkAddresses.any { it.address == peer } ||
            (local != null && links.linkAddresses.none { it.address == local })
        ) throw IOException()

        val vpn = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        val ordinary = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
        when (endpoint.route) {
            ConnectionRoute.LAN -> {
                if (vpn || !ordinary || !(capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                        capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))
                ) throw IOException()
            }
            ConnectionRoute.TAILSCALE -> {
                val phone = endpoint.tailscale?.phone ?: throw IOException()
                if (!vpn || ordinary || links.linkAddresses.none { it.address.hostAddress == phone } ||
                    (local != null && local.hostAddress != phone)
                ) throw IOException()
            }
        }
        val path = Path(name, route)
        if (!selected.compareAndSet(null, path) && selected.get() != path) throw IOException()
    }
}
