package app.agentpane.mobile

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.RouteInfo
import java.io.IOException
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicReference

internal fun requireAndroidTransport(route: ConnectionRoute, vpn: Boolean, ordinary: Boolean, local: Boolean) {
    when (route) {
        ConnectionRoute.LAN -> {
            if (vpn) throw RouteUnavailable(RouteUnavailable.Reason.VPN_ON_LAN)
            if (!ordinary || !local) throw RouteUnavailable(RouteUnavailable.Reason.LOCAL_NETWORK_REQUIRED)
        }
        ConnectionRoute.TAILSCALE -> {
            if (!vpn || ordinary) throw RouteUnavailable(RouteUnavailable.Reason.TUNNEL_REQUIRED)
        }
    }
}

internal class AndroidRoute(context: Context, private val endpoint: Endpoint) {
    private val manager = context.getSystemService(ConnectivityManager::class.java) ?: throw IOException()
    private val network = manager.activeNetwork ?: throw IOException()
    val sockets = network.socketFactory

    private data class Path(val name: String, val route: RouteInfo)
    private val selected = AtomicReference<Path?>()

    fun verify(local: InetAddress? = null) {
        if (manager.activeNetwork != network) throw IOException()
        val capabilities = manager.getNetworkCapabilities(network) ?: throw IOException()
        // A VPN may report Wi-Fi as its underlying transport but omit every LAN route.
        requireAndroidTransport(
            endpoint.route,
            vpn = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
            ordinary = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN),
            local = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET),
        )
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

        if (endpoint.route == ConnectionRoute.TAILSCALE) {
            val phone = endpoint.tailscale?.phone ?: throw IOException()
            if (links.linkAddresses.none { it.address.hostAddress == phone } ||
                (local != null && local.hostAddress != phone)
            ) throw RouteUnavailable(RouteUnavailable.Reason.TUNNEL_REQUIRED)
        }
        val path = Path(name, route)
        if (!selected.compareAndSet(null, path) && selected.get() != path) throw IOException()
    }
}
