// Maintainer tool only. AgentPane never needs access to the signing key.
import CryptoKit
import Foundation
import Security

private let contentType = "application/vnd.llmrelay.compatibility.v1+json"
private typealias SigningKey = Curve25519.Signing.PrivateKey

private func stop(_ reason: String) -> Never {
    FileHandle.standardError.write(Data((reason + "\n").utf8))
    exit(1)
}

private func hex<S: Sequence>(_ bytes: S) -> String where S.Element == UInt8 {
    bytes.map { String(format: "%02x", $0) }.joined()
}

private func query(_ slot: String) -> [String: Any] {
    guard slot.range(of: #"\A[a-z0-9][a-z0-9-]{0,63}\z"#, options: .regularExpression) != nil else {
        stop("Use a key slot with 1–64 lowercase letters, numbers or hyphens.")
    }
    return [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "com.llmrelay.compatibility.ed25519",
        kSecAttrAccount as String: slot,
        kSecAttrSynchronizable as String: false
    ]
}

private func create(_ slot: String) -> SigningKey {
    var attributes = query(slot)
    let key = SigningKey()
    attributes[kSecValueData as String] = key.rawRepresentation
    let status = SecItemAdd(attributes as CFDictionary, nil)
    if status == errSecDuplicateItem {
        stop("This signing slot already exists. Use public-key to retrieve its verification key.")
    }
    guard status == errSecSuccess else { stop("Keychain could not store the key (\(status)).") }
    return key
}

private func read(_ slot: String) throws -> SigningKey {
    var attributes = query(slot)
    attributes[kSecReturnData as String] = true
    attributes[kSecMatchLimit as String] = kSecMatchLimitOne
    var value: CFTypeRef?
    let status = SecItemCopyMatching(attributes as CFDictionary, &value)
    guard status == errSecSuccess, let raw = value as? Data else {
        stop("Cannot read the signing slot (\(status)). Check the name and unlock the login keychain.")
    }
    return try SigningKey(rawRepresentation: raw)
}

private func sign(_ payload: Data, with key: SigningKey) throws {
    // DSSE v1 authenticates both the payload type and the original bytes.
    let prefix = "DSSEv1 \(contentType.utf8.count) \(contentType) \(payload.count) "
    let message = Data(prefix.utf8) + payload
    let signature = try key.signature(for: message)
    guard key.publicKey.isValidSignature(signature, for: message) else {
        stop("Local signature check failed.")
    }
    let envelope: [String: Any] = [
        "payloadType": contentType,
        "payload": payload.base64EncodedString(),
        "signatures": [[
            "keyid": hex(SHA256.hash(data: key.publicKey.rawRepresentation)),
            "sig": signature.base64EncodedString()
        ]]
    ]
    let json = try JSONSerialization.data(withJSONObject: envelope, options: [.sortedKeys])
    FileHandle.standardOutput.write(json)
}

private func payload(_ path: String) throws -> Data {
    let data = try Data(contentsOf: URL(fileURLWithPath: path))
    guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
          object["schema"] as? Int == 1, object["entries"] is [Any] else {
        stop("Expected a reviewed version 1 compatibility catalog.")
    }
    return data
}

let args = Array(CommandLine.arguments.dropFirst())
do {
    switch (args.first, args.count) {
    case ("create", 2):
        print(hex(create(args[1]).publicKey.rawRepresentation))
    case ("public-key", 2):
        print(hex(try read(args[1]).publicKey.rawRepresentation))
    case ("sign", 4):
        let bytes = try payload(args[2])
        guard hex(SHA256.hash(data: bytes)) == args[3] else {
            stop("Catalog changed since review. Review the new file before signing.")
        }
        try sign(bytes, with: read(args[1]))
    case ("test-sign", 3):
        let bytes = try payload(args[1])
        let ephemeral = SigningKey()
        let publicHex = hex(ephemeral.publicKey.rawRepresentation) + "\n"
        try Data(publicHex.utf8).write(to: URL(fileURLWithPath: args[2]), options: .withoutOverwriting)
        try sign(bytes, with: ephemeral)
    default:
        stop("""
            compatibility-signer create SLOT
            compatibility-signer public-key SLOT
            compatibility-signer sign SLOT CATALOG REVIEWED_SHA256
            compatibility-signer test-sign CATALOG NEW_PUBLIC_KEY_FILE
            """)
    }
} catch {
    stop("Signing operation failed. Check the catalog, key slot and output path.")
}
