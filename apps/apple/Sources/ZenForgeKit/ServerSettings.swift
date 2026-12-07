import Foundation

/// Where to reach the `zf-server`, shared by both apps via `UserDefaults`.
///
/// The apps persist the chosen base URL here; `ZenForgeMac` defaults to a
/// loopback server, while the iPhone always learns its URL during pairing.
public enum ServerSettings {
    public static let defaultURL = "http://127.0.0.1:8787"
    public static let serverURLKey = "zenforge.serverURL"

    public static func savedURL(_ defaults: UserDefaults = .standard) -> String? {
        defaults.string(forKey: serverURLKey)
    }

    public static func resolvedURLString(_ defaults: UserDefaults = .standard) -> String {
        savedURL(defaults) ?? defaultURL
    }

    public static func saveURL(_ raw: String, defaults: UserDefaults = .standard) {
        defaults.set(normalized(raw), forKey: serverURLKey)
    }

    /// Trims whitespace, drops a trailing slash, and assumes `http://` when no
    /// scheme was typed (so `192.168.1.7:8787` still works from a phone).
    public static func normalized(_ raw: String) -> String {
        var value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { return defaultURL }
        if !value.contains("://") { value = "http://" + value }
        while value.hasSuffix("/") { value.removeLast() }
        return value
    }

    /// Builds a token store and client for the saved URL, if it parses.
    @MainActor
    public static func makeClient(_ raw: String, tokenStore: any TokenStore) -> ZenForgeClient? {
        ZenForgeClient(baseURLString: normalized(raw), tokenStore: tokenStore)
    }
}

/// A single run's thread: persisted history merged with the live tail.
public struct ChatThread: Sendable, Equatable {
    public var messages: [HistoryMessage]
    public var live: ZenForgeClient.LiveRun?

    /// True only for assistant messages that arrived over the live socket.
    public var liveIndices: Set<Int>

    public init(
        messages: [HistoryMessage] = [],
        live: ZenForgeClient.LiveRun? = nil,
        liveIndices: Set<Int> = []
    ) {
        self.messages = messages
        self.live = live
        self.liveIndices = liveIndices
    }
}
