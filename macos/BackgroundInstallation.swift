@MainActor
protocol InstallationObserver: AnyObject {
    func observe(live: BackgroundControl.Status?, bundledSHA256: String?, force: Bool,
                 verifying: @escaping @MainActor @Sendable () -> Void,
                 completion: @escaping @MainActor @Sendable (Result<ServiceStatus, Error>) -> Void)
    func cancel()
}
