import Foundation

// MARK: - Runs

public struct RunSummary: Codable, Hashable, Sendable, Identifiable {
    public let runId: String
    public let title: String
    public let status: String
    public let seq: UInt64
    public let turnCount: Int
    public let workspace: String?
    public let workspaceName: String?
    public let updatedAt: String?

    public var id: String { runId }

    public init(
        runId: String,
        title: String,
        status: String,
        seq: UInt64,
        turnCount: Int,
        workspace: String? = nil,
        workspaceName: String? = nil,
        updatedAt: String? = nil
    ) {
        self.runId = runId
        self.title = title
        self.status = status
        self.seq = seq
        self.turnCount = turnCount
        self.workspace = workspace
        self.workspaceName = workspaceName
        self.updatedAt = updatedAt
    }

    enum CodingKeys: String, CodingKey {
        case runId = "run_id"
        case title
        case status
        case seq
        case turnCount = "turn_count"
        case workspace
        case workspaceName = "workspace_name"
        case updatedAt = "updated_at"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        runId = try c.decode(String.self, forKey: .runId)
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? ""
        seq = try c.decodeIfPresent(UInt64.self, forKey: .seq) ?? 0
        turnCount = try c.decodeIfPresent(Int.self, forKey: .turnCount) ?? 0
        workspace = try c.decodeIfPresent(String.self, forKey: .workspace)
        workspaceName = try c.decodeIfPresent(String.self, forKey: .workspaceName)
        updatedAt = try c.decodeIfPresent(String.self, forKey: .updatedAt)
    }
}

public struct HistoryMessage: Codable, Hashable, Sendable {
    public let role: String
    public let content: String

    public init(role: String, content: String) {
        self.role = role
        self.content = content
    }
}

public struct RunHistory: Codable, Hashable, Sendable {
    public let runId: String
    public let title: String
    public let status: String
    public let lastSeq: UInt64
    public let turnCount: Int
    public let workspace: String?
    public let workspaceName: String?
    public let messages: [HistoryMessage]

    public init(
        runId: String,
        title: String,
        status: String,
        lastSeq: UInt64,
        turnCount: Int,
        workspace: String? = nil,
        workspaceName: String? = nil,
        messages: [HistoryMessage]
    ) {
        self.runId = runId
        self.title = title
        self.status = status
        self.lastSeq = lastSeq
        self.turnCount = turnCount
        self.workspace = workspace
        self.workspaceName = workspaceName
        self.messages = messages
    }

    enum CodingKeys: String, CodingKey {
        case runId = "run_id"
        case title
        case status
        case lastSeq = "last_seq"
        case turnCount = "turn_count"
        case workspace
        case workspaceName = "workspace_name"
        case messages
    }
}

public struct CreateRunResponse: Codable, Hashable, Sendable {
    public let runId: String
    public let content: String?
    public let jobId: String?

    public init(runId: String, content: String? = nil, jobId: String? = nil) {
        self.runId = runId
        self.content = content
        self.jobId = jobId
    }

    enum CodingKeys: String, CodingKey {
        case runId = "run_id"
        case content
        case jobId = "job_id"
    }
}

public enum RunDecision: String, Codable, Sendable {
    case approved
    case approvedForSession = "approved_for_session"
    case denied
}

// MARK: - Events

/// Flat event record as emitted by `zf-server` (`{seq, ts, type, ...}`).
/// Typed payload accessors mirror the `zf_core::Event` variants.
public struct EventRecord: Codable, Hashable, Sendable {
    public let seq: UInt64
    public let ts: String
    public let type: String
    public let raw: JSONValue

    public init(seq: UInt64, ts: String, type: String, raw: JSONValue) {
        self.seq = seq
        self.ts = ts
        self.type = type
        self.raw = raw
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        seq = try container.decode(UInt64.self, forKey: .seq)
        ts = try container.decode(String.self, forKey: .ts)
        type = try container.decode(String.self, forKey: .type)
        raw = try JSONValue(from: decoder)
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(seq, forKey: .seq)
        try container.encode(ts, forKey: .ts)
        try container.encode(type, forKey: .type)
        try raw.encode(to: encoder)
    }

    enum CodingKeys: String, CodingKey {
        case seq, ts, type
    }

    public var content: String? { raw["content"]?.stringValue }
    public var delta: String? { raw["content"]?.stringValue }
    public var output: String? { raw["output"]?.stringValue }
    public var error: String? { raw["error"]?.stringValue }
    public var toolName: String? { raw["name"]?.stringValue }
    public var callId: String? { raw["call_id"]?.stringValue }
    public var isError: Bool { raw["is_error"]?.boolValue ?? false }

    public var isTerminal: Bool {
        type == "run_completed" || type == "run_failed" || type == "run_cancelled"
    }
}

// MARK: - Approvals

public struct ApprovalRequest: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let runId: String
    public let kind: JSONValue
    public let reason: String
    public let createdAt: String

    public init(id: String, runId: String, kind: JSONValue, reason: String, createdAt: String) {
        self.id = id
        self.runId = runId
        self.kind = kind
        self.reason = reason
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id
        case runId = "run_id"
        case kind
        case reason
        case createdAt = "created_at"
    }

    public var kindType: String { kind["type"]?.stringValue ?? "" }
}

// MARK: - Bots

public struct BotDefinition: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let description: String
    public let instructions: String
    public let memoryNamespace: String
    public let workspace: String?
    public let scheduleSpec: String?
    public let timezone: String
    public let maxTokens: UInt64?
    public let maxToolCalls: Int?
    public let maxWallTimeSecs: UInt64?
    public let allowOverlap: Bool
    public let enabled: Bool
    public let createdAt: String
    public let updatedAt: String

    public init(
        id: String,
        name: String,
        description: String = "",
        instructions: String = "",
        memoryNamespace: String = "",
        workspace: String? = nil,
        scheduleSpec: String? = nil,
        timezone: String = "UTC",
        maxTokens: UInt64? = nil,
        maxToolCalls: Int? = nil,
        maxWallTimeSecs: UInt64? = nil,
        allowOverlap: Bool = false,
        enabled: Bool = true,
        createdAt: String = "",
        updatedAt: String = ""
    ) {
        self.id = id
        self.name = name
        self.description = description
        self.instructions = instructions
        self.memoryNamespace = memoryNamespace
        self.workspace = workspace
        self.scheduleSpec = scheduleSpec
        self.timezone = timezone
        self.maxTokens = maxTokens
        self.maxToolCalls = maxToolCalls
        self.maxWallTimeSecs = maxWallTimeSecs
        self.allowOverlap = allowOverlap
        self.enabled = enabled
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }

    enum CodingKeys: String, CodingKey {
        case id, name, description, instructions
        case memoryNamespace = "memory_namespace"
        case workspace
        case scheduleSpec = "schedule_spec"
        case timezone
        case maxTokens = "max_tokens"
        case maxToolCalls = "max_tool_calls"
        case maxWallTimeSecs = "max_wall_time_secs"
        case allowOverlap = "allow_overlap"
        case enabled
        case createdAt = "created_at"
        case updatedAt = "updated_at"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        instructions = try c.decodeIfPresent(String.self, forKey: .instructions) ?? ""
        memoryNamespace = try c.decodeIfPresent(String.self, forKey: .memoryNamespace) ?? id
        workspace = try c.decodeIfPresent(String.self, forKey: .workspace)
        scheduleSpec = try c.decodeIfPresent(String.self, forKey: .scheduleSpec)
        timezone = try c.decodeIfPresent(String.self, forKey: .timezone) ?? "UTC"
        maxTokens = try c.decodeIfPresent(UInt64.self, forKey: .maxTokens)
        maxToolCalls = try c.decodeIfPresent(Int.self, forKey: .maxToolCalls)
        maxWallTimeSecs = try c.decodeIfPresent(UInt64.self, forKey: .maxWallTimeSecs)
        allowOverlap = try c.decodeIfPresent(Bool.self, forKey: .allowOverlap) ?? false
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
        updatedAt = try c.decodeIfPresent(String.self, forKey: .updatedAt) ?? ""
    }
}

public struct CreateBotRequest: Codable, Hashable, Sendable {
    public var name: String
    public var description: String
    public var instructions: String
    public var memoryNamespace: String?
    public var workspace: String?
    public var scheduleSpec: String?
    public var timezone: String?
    public var enabled: Bool?

    public init(
        name: String,
        description: String = "",
        instructions: String = "",
        memoryNamespace: String? = nil,
        workspace: String? = nil,
        scheduleSpec: String? = nil,
        timezone: String? = nil,
        enabled: Bool? = nil
    ) {
        self.name = name
        self.description = description
        self.instructions = instructions
        self.memoryNamespace = memoryNamespace
        self.workspace = workspace
        self.scheduleSpec = scheduleSpec
        self.timezone = timezone
        self.enabled = enabled
    }

    enum CodingKeys: String, CodingKey {
        case name, description, instructions
        case memoryNamespace = "memory_namespace"
        case workspace
        case scheduleSpec = "schedule_spec"
        case timezone
        case enabled
    }
}

public struct BotActivity: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let botId: String
    public let runId: String?
    public let trigger: String
    public let status: String
    public let startedAt: String
    public let finishedAt: String?
    public let summary: String?
    public let error: String?

    public init(
        id: String,
        botId: String,
        runId: String? = nil,
        trigger: String,
        status: String,
        startedAt: String,
        finishedAt: String? = nil,
        summary: String? = nil,
        error: String? = nil
    ) {
        self.id = id
        self.botId = botId
        self.runId = runId
        self.trigger = trigger
        self.status = status
        self.startedAt = startedAt
        self.finishedAt = finishedAt
        self.summary = summary
        self.error = error
    }

    enum CodingKeys: String, CodingKey {
        case id
        case botId = "bot_id"
        case runId = "run_id"
        case trigger, status
        case startedAt = "started_at"
        case finishedAt = "finished_at"
        case summary, error
    }
}

public struct BotTriggerResponse: Codable, Hashable, Sendable {
    public let runId: String?
    public let activity: BotActivity?

    public init(runId: String? = nil, activity: BotActivity? = nil) {
        self.runId = runId
        self.activity = activity
    }

    enum CodingKeys: String, CodingKey {
        case runId = "run_id"
        case activity
    }
}

// MARK: - Artifacts

public struct ArtifactMeta: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let sha256: String
    public let mimeType: String
    public let filename: String
    public let sizeBytes: UInt64
    public let runId: String?
    public let createdAt: String

    public init(
        id: String,
        sha256: String,
        mimeType: String,
        filename: String,
        sizeBytes: UInt64,
        runId: String? = nil,
        createdAt: String
    ) {
        self.id = id
        self.sha256 = sha256
        self.mimeType = mimeType
        self.filename = filename
        self.sizeBytes = sizeBytes
        self.runId = runId
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id, sha256
        case mimeType = "mime_type"
        case filename
        case sizeBytes = "size_bytes"
        case runId = "run_id"
        case createdAt = "created_at"
    }
}

/// Inline reference parsed from a tool result: `[artifact:image id=... url=/artifacts/<id> mime=... bytes=...]`.
public struct ArtifactImageRef: Hashable, Sendable, Identifiable {
    public let id: String
    public let url: String
    public let mime: String
    public let bytes: UInt64

    public init(id: String, url: String, mime: String, bytes: UInt64) {
        self.id = id
        self.url = url
        self.mime = mime
        self.bytes = bytes
    }
}

/// Extracts every `[artifact:image ...]` marker from free text (tool output, streamed deltas).
public func parseArtifactImages(from text: String) -> [ArtifactImageRef] {
    parseArtifactImageRefs(text)
}

private func parseArtifactImageRefs(_ text: String) -> [ArtifactImageRef] {
    let pattern = #"\[artifact:image\s+([^\]]*)\]"#
    guard let regex = try? NSRegularExpression(pattern: pattern) else { return [] }
    let ns = text as NSString
    var refs: [ArtifactImageRef] = []
    for match in regex.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
        guard match.numberOfRanges > 1 else { continue }
        let attrs = ns.substring(with: match.range(at: 1))
        guard let id = artifactAttr(attrs, "id") else { continue }
        let url = artifactAttr(attrs, "url") ?? "/artifacts/\(id)"
        let mime = artifactAttr(attrs, "mime") ?? "image/*"
        let bytes = artifactAttr(attrs, "bytes").flatMap(UInt64.init) ?? 0
        refs.append(ArtifactImageRef(id: id, url: url, mime: mime, bytes: bytes))
    }
    return refs
}

public extension String {
    func parseArtifactImages() -> [ArtifactImageRef] {
        parseArtifactImageRefs(self)
    }
}

private func artifactAttr(_ attrs: String, _ key: String) -> String? {
    guard let regex = try? NSRegularExpression(pattern: "\(key)=([^\\s\\]]+)") else { return nil }
    let ns = attrs as NSString
    guard let match = regex.firstMatch(in: attrs, range: NSRange(location: 0, length: ns.length)),
          match.numberOfRanges > 1 else { return nil }
    return ns.substring(with: match.range(at: 1))
}

// MARK: - Devices & Pairing

public struct DeviceRecord: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let createdAt: String

    public init(id: String, name: String, createdAt: String) {
        self.id = id
        self.name = name
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id, name
        case createdAt = "created_at"
    }
}

public struct PairingStartResponse: Codable, Hashable, Sendable {
    public let code: String
    public let expiresAt: String
    public let pairPath: String
    /// LAN address advertised by the server so a phone on the same network can
    /// reach it (the Mac may only see `127.0.0.1`). Absent on older servers.
    public let lanIp: String?

    public init(code: String, expiresAt: String, pairPath: String, lanIp: String? = nil) {
        self.code = code
        self.expiresAt = expiresAt
        self.pairPath = pairPath
        self.lanIp = lanIp
    }

    enum CodingKeys: String, CodingKey {
        case code
        case expiresAt = "expires_at"
        case pairPath = "pair_path"
        case lanIp = "lan_ip"
    }
}

/// Parsed pairing payload carried by a QR code.
public struct PairingQRPayload: Hashable, Sendable {
    public let serverURL: String
    public let code: String

    public init(serverURL: String, code: String) {
        self.serverURL = serverURL
        self.code = code
    }
}

/// Parses the QR payloads emitted for pairing:
///
/// * `http(s)://<host>[:port]/#pair=<6-digit-code>`
/// * `zenforge://pair?url=<encoded_url>&code=<6-digit-code>`
///
/// Returns `nil` when the string is neither format or the code is not a
/// 6-digit number.
public func parsePairingQRPayload(_ raw: String) -> (serverURL: String, code: String)? {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }

    if let payload = parseZenforgePairURL(trimmed) { return payload }
    if let payload = parseHttpPairURL(trimmed) { return payload }
    return nil
}

private func isSixDigitCode(_ value: String) -> Bool {
    value.count == 6 && value.allSatisfy(\.isNumber)
}

private func parseZenforgePairURL(_ raw: String) -> (serverURL: String, code: String)? {
    guard let components = URLComponents(string: raw),
          components.scheme?.lowercased() == "zenforge",
          components.host?.lowercased() == "pair" else { return nil }
    let items = components.queryItems ?? []
    guard let code = items.first(where: { $0.name == "code" })?.value,
          isSixDigitCode(code),
          let urlValue = items.first(where: { $0.name == "url" })?.value else { return nil }
    let url = urlValue.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !url.isEmpty else { return nil }
    return (serverURL: url, code: code)
}

private func parseHttpPairURL(_ raw: String) -> (serverURL: String, code: String)? {
    guard let components = URLComponents(string: raw),
          let scheme = components.scheme?.lowercased(),
          scheme == "http" || scheme == "https",
          let host = components.host, !host.isEmpty,
          let fragment = components.fragment else { return nil }

    let pairs = fragment.split(separator: "&", omittingEmptySubsequences: true)
    guard let pair = pairs.first(where: { $0.hasPrefix("pair=") }) else { return nil }
    let code = String(pair.dropFirst("pair=".count))
    guard isSixDigitCode(code) else { return nil }

    var base = URLComponents()
    base.scheme = scheme
    base.host = host
    base.port = components.port
    var path = components.path
    while path.hasSuffix("/") { path.removeLast() }
    base.path = path
    guard let serverURL = base.url?.absoluteString else { return nil }
    return (serverURL: serverURL, code: code)
}

public struct PairingCompleteResponse: Codable, Hashable, Sendable {
    public let device: DeviceRecord
    public let token: String

    public init(device: DeviceRecord, token: String) {
        self.device = device
        self.token = token
    }
}

// MARK: - Config

public struct ModelConfigView: Codable, Hashable, Sendable {
    public let provider: String
    public let baseUrl: String
    public let model: String
    public let apiKeySet: Bool
    public let activeProfile: String
    public let reasoningEffort: String
    public let profiles: [ModelProfileView]
    /// Reasoning efforts the server accepts for the active profile; servers
    /// that predate the field get the full ladder.
    public let supportedEfforts: [String]

    public static let defaultSupportedEfforts = ["off", "auto", "low", "medium", "high", "xhigh", "max"]

    public init(
        provider: String,
        baseUrl: String,
        model: String,
        apiKeySet: Bool,
        activeProfile: String = "",
        reasoningEffort: String = "",
        profiles: [ModelProfileView] = [],
        supportedEfforts: [String] = ModelConfigView.defaultSupportedEfforts
    ) {
        self.provider = provider
        self.baseUrl = baseUrl
        self.model = model
        self.apiKeySet = apiKeySet
        self.activeProfile = activeProfile
        self.reasoningEffort = reasoningEffort
        self.profiles = profiles
        self.supportedEfforts = supportedEfforts
    }

    enum CodingKeys: String, CodingKey {
        case provider
        case baseUrl = "base_url"
        case model
        case apiKeySet = "api_key_set"
        case activeProfile = "active_profile"
        case reasoningEffort = "reasoning_effort"
        case profiles
        case supportedEfforts = "supported_efforts"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = try c.decodeIfPresent(String.self, forKey: .provider) ?? "fake"
        baseUrl = try c.decodeIfPresent(String.self, forKey: .baseUrl) ?? ""
        model = try c.decodeIfPresent(String.self, forKey: .model) ?? ""
        apiKeySet = try c.decodeIfPresent(Bool.self, forKey: .apiKeySet) ?? false
        activeProfile = try c.decodeIfPresent(String.self, forKey: .activeProfile) ?? ""
        reasoningEffort = try c.decodeIfPresent(String.self, forKey: .reasoningEffort) ?? "auto"
        profiles = try c.decodeIfPresent([ModelProfileView].self, forKey: .profiles) ?? []
        let efforts = try c.decodeIfPresent([String].self, forKey: .supportedEfforts) ?? []
        supportedEfforts = efforts.isEmpty ? Self.defaultSupportedEfforts : efforts
    }
}

/// Key-free view of one selectable model profile (`GET /config/model` `profiles[]`).
public struct ModelProfileView: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let provider: String
    public let baseUrl: String
    public let model: String
    public let apiKeySet: Bool
    public let active: Bool

    public init(
        id: String,
        name: String = "",
        provider: String = "fake",
        baseUrl: String = "",
        model: String = "",
        apiKeySet: Bool = false,
        active: Bool = false
    ) {
        self.id = id
        self.name = name.isEmpty ? id : name
        self.provider = provider
        self.baseUrl = baseUrl
        self.model = model
        self.apiKeySet = apiKeySet
        self.active = active
    }

    enum CodingKeys: String, CodingKey {
        case id, name, provider
        case baseUrl = "base_url"
        case model
        case apiKeySet = "api_key_set"
        case active
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        provider = try c.decodeIfPresent(String.self, forKey: .provider) ?? "fake"
        baseUrl = try c.decodeIfPresent(String.self, forKey: .baseUrl) ?? ""
        model = try c.decodeIfPresent(String.self, forKey: .model) ?? ""
        apiKeySet = try c.decodeIfPresent(Bool.self, forKey: .apiKeySet) ?? false
        active = try c.decodeIfPresent(Bool.self, forKey: .active) ?? false
    }
}

/// Outcome of `POST /config/model/test` (`{ok, reply}` or `{ok: false, error}`).
public struct ModelProbeResult: Codable, Hashable, Sendable {
    public let ok: Bool
    public let latencyMs: UInt64?
    public let error: String?
    public let reply: String?

    public init(ok: Bool, latencyMs: UInt64? = nil, error: String? = nil, reply: String? = nil) {
        self.ok = ok
        self.latencyMs = latencyMs
        self.error = error
        self.reply = reply
    }

    enum CodingKeys: String, CodingKey {
        case ok
        case latencyMs = "latency_ms"
        case error, reply
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ok = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        latencyMs = try c.decodeIfPresent(UInt64.self, forKey: .latencyMs)
        error = try c.decodeIfPresent(String.self, forKey: .error)
        reply = try c.decodeIfPresent(String.self, forKey: .reply)
    }
}

/// One durable memory entry returned by `GET /memories`.
public struct MemoryEntry: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let scope: String
    public let project: String?
    public let text: String
    public let tags: [String]
    public let createdAt: String

    public init(
        id: String,
        scope: String = "",
        project: String? = nil,
        text: String,
        tags: [String] = [],
        createdAt: String = ""
    ) {
        self.id = id
        self.scope = scope
        self.project = project
        self.text = text
        self.tags = tags
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id, scope, project, text, tags
        case createdAt = "created_at"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
        scope = try c.decodeIfPresent(String.self, forKey: .scope) ?? ""
        project = try c.decodeIfPresent(String.self, forKey: .project)
        text = try c.decodeIfPresent(String.self, forKey: .text) ?? ""
        tags = try c.decodeIfPresent([String].self, forKey: .tags) ?? []
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
    }
}

public struct WebConfigView: Codable, Hashable, Sendable {
    public let searxngUrl: String
    public let jinaFallback: Bool
    public let rrfMerge: Bool
    public let exaApiKeySet: Bool
    public let tavilyApiKeySet: Bool
    public let braveApiKeySet: Bool

    public init(
        searxngUrl: String,
        jinaFallback: Bool,
        rrfMerge: Bool,
        exaApiKeySet: Bool,
        tavilyApiKeySet: Bool,
        braveApiKeySet: Bool
    ) {
        self.searxngUrl = searxngUrl
        self.jinaFallback = jinaFallback
        self.rrfMerge = rrfMerge
        self.exaApiKeySet = exaApiKeySet
        self.tavilyApiKeySet = tavilyApiKeySet
        self.braveApiKeySet = braveApiKeySet
    }

    enum CodingKeys: String, CodingKey {
        case searxngUrl = "searxng_url"
        case jinaFallback = "jina_fallback"
        case rrfMerge = "rrf_merge"
        case exaApiKeySet = "exa_api_key_set"
        case tavilyApiKeySet = "tavily_api_key_set"
        case braveApiKeySet = "brave_api_key_set"
    }
}

public struct WebProbeResult: Codable, Hashable, Sendable {
    public let ok: Bool
    public let hits: Int
    public let provider: String
    public let providers: [String]
    public let cached: Bool
    public let latencyMs: UInt64
    public let error: String?

    public init(
        ok: Bool,
        hits: Int = 0,
        provider: String = "",
        providers: [String] = [],
        cached: Bool = false,
        latencyMs: UInt64 = 0,
        error: String? = nil
    ) {
        self.ok = ok
        self.hits = hits
        self.provider = provider
        self.providers = providers
        self.cached = cached
        self.latencyMs = latencyMs
        self.error = error
    }

    enum CodingKeys: String, CodingKey {
        case ok, hits, provider, providers, cached
        case latencyMs = "latency_ms"
        case error
    }
}

// MARK: - Extensions (Skills & MCP)

/// One installed agent skill (`SKILL.md` in the server's skills dir).
public struct SkillItem: Codable, Hashable, Sendable, Identifiable {
    public let name: String
    public let description: String
    public let path: String
    public let source: String

    public var id: String { name }

    public init(name: String, description: String = "", path: String = "", source: String = "local") {
        self.name = name
        self.description = description
        self.path = path
        self.source = source
    }

    enum CodingKeys: String, CodingKey {
        case name, description, path, source
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        path = try c.decodeIfPresent(String.self, forKey: .path) ?? ""
        source = try c.decodeIfPresent(String.self, forKey: .source) ?? "local"
    }
}

/// One curated skill in the Discover catalog (`GET /skills` `catalog[]`).
public struct SkillCatalogItem: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let category: String
    public let description: String
    public let content: String
    public let featured: Bool

    public init(
        id: String,
        name: String,
        category: String = "",
        description: String = "",
        content: String = "",
        featured: Bool = false
    ) {
        self.id = id
        self.name = name
        self.category = category
        self.description = description
        self.content = content
        self.featured = featured
    }

    enum CodingKeys: String, CodingKey {
        case id, name, category, description, content, featured
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        category = try c.decodeIfPresent(String.self, forKey: .category) ?? ""
        description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        content = try c.decodeIfPresent(String.self, forKey: .content) ?? ""
        featured = try c.decodeIfPresent(Bool.self, forKey: .featured) ?? false
    }
}

/// One registered stdio MCP server.
public struct McpServerItem: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let command: String
    public let args: [String]
    public let enabled: Bool

    public init(id: String, name: String, command: String, args: [String] = [], enabled: Bool = true) {
        self.id = id
        self.name = name
        self.command = command
        self.args = args
        self.enabled = enabled
    }

    enum CodingKeys: String, CodingKey {
        case id, name, command, args, enabled
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        command = try c.decodeIfPresent(String.self, forKey: .command) ?? ""
        args = try c.decodeIfPresent([String].self, forKey: .args) ?? []
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? true
    }
}

/// One-click stdio MCP server preset surfaced in the Extensions hub.
public struct McpPreset: Hashable, Sendable, Identifiable, Codable {
    public let name: String
    public let command: String
    public let args: [String]
    public let summary: String
    public let category: String
    public let descriptionText: String
    public let featured: Bool

    public var id: String { name }

    public init(
        name: String,
        command: String,
        args: [String],
        summary: String,
        category: String = "",
        description: String = "",
        featured: Bool = false
    ) {
        self.name = name
        self.command = command
        self.args = args
        self.summary = summary
        self.category = category
        self.descriptionText = description.isEmpty ? summary : description
        self.featured = featured
    }

    /// Decodes presets from the server's `GET /mcp/servers` `presets[]` payload.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        command = try c.decodeIfPresent(String.self, forKey: .command) ?? ""
        args = try c.decodeIfPresent([String].self, forKey: .args) ?? []
        let desc = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
        let sum = try c.decodeIfPresent(String.self, forKey: .summary) ?? ""
        descriptionText = desc.isEmpty ? sum : desc
        summary = sum.isEmpty ? desc : sum
        category = try c.decodeIfPresent(String.self, forKey: .category) ?? ""
        featured = try c.decodeIfPresent(Bool.self, forKey: .featured) ?? false
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(name, forKey: .name)
        try c.encode(command, forKey: .command)
        try c.encode(args, forKey: .args)
        try c.encode(descriptionText, forKey: .description)
        try c.encode(category, forKey: .category)
        try c.encode(featured, forKey: .featured)
    }

    enum CodingKeys: String, CodingKey {
        case name, command, args, description, summary, category, featured
    }

    public static let builtIns: [McpPreset] = [
        McpPreset(
            name: "Playwright Browser",
            command: "npx",
            args: ["-y", "@playwright/mcp", "--headless"],
            summary: "Drive a headless Chromium: navigate, click, fill forms, and capture screenshots.",
            category: "Browser",
            featured: true
        ),
        McpPreset(
            name: "Context7 Docs",
            command: "npx",
            args: ["-y", "@upstash/context7-mcp"],
            summary: "Pull up-to-date library documentation into the model's context on demand.",
            category: "Docs & Search",
            featured: true
        ),
        McpPreset(
            name: "Filesystem",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-filesystem", "."],
            summary: "Read, write, and search files through the reference filesystem server.",
            category: "Coding",
            featured: true
        ),
        McpPreset(
            name: "GitHub",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-github"],
            summary: "Manage repositories, issues, and pull requests with the GitHub API.",
            category: "Coding",
            featured: true
        ),
        McpPreset(
            name: "Sequential Thinking",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-sequential-thinking"],
            summary: "Structured multi-step reasoning scratchpad for complex planning tasks.",
            category: "Productivity",
            featured: true
        ),
        McpPreset(
            name: "Git",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-git", "--repository", "."],
            summary: "Inspect commits, diffs, and branches of a local git repository.",
            category: "Coding"
        ),
        McpPreset(
            name: "SQLite",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-sqlite", "data.db"],
            summary: "Run read and write SQL queries against a local SQLite database.",
            category: "Data"
        ),
        McpPreset(
            name: "PostgreSQL",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-postgres"],
            summary: "Inspect schemas and query a PostgreSQL database in read-only mode.",
            category: "Data"
        ),
        McpPreset(
            name: "Fetch Web",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-fetch"],
            summary: "Fetch web pages and convert their content to clean markdown.",
            category: "Docs & Search"
        ),
        McpPreset(
            name: "Memory Graph",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-memory"],
            summary: "Persist notes as a knowledge graph that survives across conversations.",
            category: "Productivity"
        ),
        McpPreset(
            name: "Puppeteer",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-puppeteer"],
            summary: "Automate a browser and scrape rendered pages with Puppeteer.",
            category: "Browser"
        ),
        McpPreset(
            name: "Slack",
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-slack"],
            summary: "Read channels and post messages in a Slack workspace.",
            category: "Productivity"
        ),
    ]
}

/// `GET/POST /config/runtime`: active workspace and safety modes.
public struct RuntimeConfigView: Codable, Hashable, Sendable {
    public let workspaceRoot: String
    public let sandboxMode: String
    public let approvalMode: String
    /// Current git branch of the active workspace, when it is a checkout.
    public let gitBranch: String?

    public init(
        workspaceRoot: String,
        sandboxMode: String,
        approvalMode: String,
        gitBranch: String? = nil
    ) {
        self.workspaceRoot = workspaceRoot
        self.sandboxMode = sandboxMode
        self.approvalMode = approvalMode
        self.gitBranch = gitBranch
    }

    enum CodingKeys: String, CodingKey {
        case workspaceRoot = "workspace_root"
        case sandboxMode = "sandbox_mode"
        case approvalMode = "approval_mode"
        case gitBranch = "git_branch"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        workspaceRoot = try c.decodeIfPresent(String.self, forKey: .workspaceRoot) ?? ""
        sandboxMode = try c.decodeIfPresent(String.self, forKey: .sandboxMode) ?? ""
        approvalMode = try c.decodeIfPresent(String.self, forKey: .approvalMode) ?? ""
        gitBranch = try c.decodeIfPresent(String.self, forKey: .gitBranch)
    }

    /// Short directory name shown in the sidebar (`/a/zenforge-rs` -> `zenforge-rs`).
    public var workspaceName: String {
        let trimmed = workspaceRoot.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else { return workspaceRoot.isEmpty ? "No Workspace" : workspaceRoot }
        return URL(fileURLWithPath: workspaceRoot).lastPathComponent
    }
}

public struct JobRecord: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let name: String
    public let status: JSONValue
    public let createdAt: String
    public let startedAt: String?
    public let finishedAt: String?
    public let output: String?
    public let error: String?

    public init(
        id: String,
        name: String,
        status: JSONValue,
        createdAt: String,
        startedAt: String? = nil,
        finishedAt: String? = nil,
        output: String? = nil,
        error: String? = nil
    ) {
        self.id = id
        self.name = name
        self.status = status
        self.createdAt = createdAt
        self.startedAt = startedAt
        self.finishedAt = finishedAt
        self.output = output
        self.error = error
    }

    enum CodingKeys: String, CodingKey {
        case id, name, status
        case createdAt = "created_at"
        case startedAt = "started_at"
        case finishedAt = "finished_at"
        case output, error
    }
}

// MARK: - Multi-agent Teams

/// One unit of work in a team DAG (`POST /teams/run` task input).
public struct TeamTaskSpecInput: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var role: String
    public var prompt: String
    public var dependsOn: [String]
    public var writeIsolated: Bool

    public init(
        id: String,
        role: String,
        prompt: String,
        dependsOn: [String] = [],
        writeIsolated: Bool = false
    ) {
        self.id = id
        self.role = role
        self.prompt = prompt
        self.dependsOn = dependsOn
        self.writeIsolated = writeIsolated
    }

    enum CodingKeys: String, CodingKey {
        case id, role, prompt
        case dependsOn = "depends_on"
        case writeIsolated = "write_isolated"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        role = try c.decode(String.self, forKey: .role)
        prompt = try c.decode(String.self, forKey: .prompt)
        dependsOn = try c.decodeIfPresent([String].self, forKey: .dependsOn) ?? []
        writeIsolated = try c.decodeIfPresent(Bool.self, forKey: .writeIsolated) ?? false
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(role, forKey: .role)
        try c.encode(prompt, forKey: .prompt)
        try c.encode(dependsOn, forKey: .dependsOn)
        try c.encode(writeIsolated, forKey: .writeIsolated)
    }
}

/// Outcome of one task in a team run.
public struct TeamTaskResult: Codable, Hashable, Sendable, Identifiable {
    public let taskId: String
    public let role: String
    public let status: String
    public let summary: String
    public let error: String?
    public let tokensUsed: UInt64
    public let durationMs: UInt64

    public var id: String { taskId }

    public init(
        taskId: String,
        role: String,
        status: String,
        summary: String = "",
        error: String? = nil,
        tokensUsed: UInt64 = 0,
        durationMs: UInt64 = 0
    ) {
        self.taskId = taskId
        self.role = role
        self.status = status
        self.summary = summary
        self.error = error
        self.tokensUsed = tokensUsed
        self.durationMs = durationMs
    }

    enum CodingKeys: String, CodingKey {
        case taskId = "task_id"
        case role, status, summary, error
        case tokensUsed = "tokens_used"
        case durationMs = "duration_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        taskId = try c.decode(String.self, forKey: .taskId)
        role = try c.decodeIfPresent(String.self, forKey: .role) ?? ""
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? ""
        summary = try c.decodeIfPresent(String.self, forKey: .summary) ?? ""
        error = try c.decodeIfPresent(String.self, forKey: .error)
        tokensUsed = try c.decodeIfPresent(UInt64.self, forKey: .tokensUsed) ?? 0
        durationMs = try c.decodeIfPresent(UInt64.self, forKey: .durationMs) ?? 0
    }
}

/// One entry on a team's shared message board.
public struct BoardMessage: Codable, Hashable, Sendable, Identifiable {
    public let id: String
    public let teamId: String
    public let from: String
    public let to: String?
    public let kind: String
    public let body: String
    public let createdAt: String

    public init(
        id: String,
        teamId: String,
        from: String,
        to: String? = nil,
        kind: String,
        body: String,
        createdAt: String
    ) {
        self.id = id
        self.teamId = teamId
        self.from = from
        self.to = to
        self.kind = kind
        self.body = body
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey {
        case id
        case teamId = "team_id"
        case from, to, kind, body
        case createdAt = "created_at"
    }

    /// The board id is a monotonic integer on the server; accept either a
    /// string or a number so the DTO survives both encodings.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        if let stringId = try? c.decode(String.self, forKey: .id) {
            id = stringId
        } else {
            let numberId = try c.decode(UInt64.self, forKey: .id)
            id = String(numberId)
        }
        teamId = try c.decodeIfPresent(String.self, forKey: .teamId) ?? ""
        from = try c.decodeIfPresent(String.self, forKey: .from) ?? ""
        if let recipient = try? c.decodeIfPresent(String.self, forKey: .to) {
            to = recipient
        } else {
            to = nil
        }
        kind = try c.decodeIfPresent(String.self, forKey: .kind) ?? ""
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(teamId, forKey: .teamId)
        try c.encode(from, forKey: .from)
        try c.encodeIfPresent(to, forKey: .to)
        try c.encode(kind, forKey: .kind)
        try c.encode(body, forKey: .body)
        try c.encode(createdAt, forKey: .createdAt)
    }
}

/// Outcome of a whole team run (`POST /teams/run`, `GET /teams`).
public struct TeamRunRecord: Codable, Hashable, Sendable, Identifiable {
    public let teamId: String
    public let createdAt: String
    public let status: String
    public let totalTokens: UInt64
    public let results: [TeamTaskResult]
    public let boardMessages: [BoardMessage]
    public let error: String?

    public var id: String { teamId }

    public init(
        teamId: String,
        createdAt: String = "",
        status: String = "",
        totalTokens: UInt64 = 0,
        results: [TeamTaskResult] = [],
        boardMessages: [BoardMessage] = [],
        error: String? = nil
    ) {
        self.teamId = teamId
        self.createdAt = createdAt
        self.status = status
        self.totalTokens = totalTokens
        self.results = results
        self.boardMessages = boardMessages
        self.error = error
    }

    enum CodingKeys: String, CodingKey {
        case teamId = "team_id"
        case createdAt = "created_at"
        case status
        case totalTokens = "total_tokens"
        case results
        case boardMessages = "board_messages"
        case error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        teamId = try c.decodeIfPresent(String.self, forKey: .teamId) ?? ""
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? ""
        totalTokens = try c.decodeIfPresent(UInt64.self, forKey: .totalTokens) ?? 0
        results = try c.decodeIfPresent([TeamTaskResult].self, forKey: .results) ?? []
        boardMessages = try c.decodeIfPresent([BoardMessage].self, forKey: .boardMessages) ?? []
        error = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

// MARK: - Computer use / desktop & browser control

/// State reported by `GET /computer/status`.
public struct ComputerStatus: Codable, Hashable, Sendable {
    public let enabled: Bool
    public let killed: Bool
    public let browserEnabled: Bool
    public let platform: String

    public init(
        enabled: Bool,
        killed: Bool,
        browserEnabled: Bool = false,
        platform: String = ""
    ) {
        self.enabled = enabled
        self.killed = killed
        self.browserEnabled = browserEnabled
        self.platform = platform
    }

    enum CodingKeys: String, CodingKey {
        case enabled, killed
        case browserEnabled = "browser_enabled"
        case platform
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        killed = try c.decodeIfPresent(Bool.self, forKey: .killed) ?? false
        browserEnabled = try c.decodeIfPresent(Bool.self, forKey: .browserEnabled) ?? false
        platform = try c.decodeIfPresent(String.self, forKey: .platform) ?? ""
    }
}

// MARK: - WebSocket frames

/// Server-to-client frames on `/ws` (`zenforge-ws-mux/1`).
public enum WsServerFrame: Hashable, Sendable {
    case ready(protocolVersion: String, streams: [String])
    /// One streamed event record (`stream == "run"`).
    case event(id: String, stream: String, runId: String?, record: EventRecord)
    /// Latest snapshot of `approvals` or `jobs`.
    case snapshot(id: String, stream: String, data: JSONValue)
    /// End of a run stream once the run reached a terminal event.
    case eof(id: String, stream: String)
    /// Command acknowledgment (`resolve_approval`, `cancel_run`).
    case ack(action: String, ok: Bool, error: String?)
    case pong
    case error(id: String?, message: String)
    case unknown(op: String)

    public init(jsonData: Data) throws {
        let value = try JSONDecoder().decode(JSONValue.self, from: jsonData)
        self = try Self.decode(fromValue: value)
    }

    public init(jsonString: String) throws {
        guard let data = jsonString.data(using: .utf8) else { throw ZenForgeError.invalidURL(jsonString) }
        try self.init(jsonData: data)
    }

    public static func decode(fromValue value: JSONValue) throws -> WsServerFrame {
        let op = value["op"]?.stringValue ?? ""
        switch op {
        case "ready":
            let streamValues = value["streams"]?.arrayValue ?? []
            return .ready(
                protocolVersion: value["protocol"]?.stringValue ?? "",
                streams: streamValues.compactMap(\.stringValue)
            )
        case "event":
            let data = value["data"] ?? .null
            let record = try data.decodeJSON(EventRecord.self)
            return .event(
                id: value["id"]?.stringValue ?? "",
                stream: value["stream"]?.stringValue ?? "run",
                runId: value["run_id"]?.stringValue,
                record: record
            )
        case "snapshot":
            return .snapshot(
                id: value["id"]?.stringValue ?? "",
                stream: value["stream"]?.stringValue ?? "",
                data: value["data"] ?? .null
            )
        case "eof":
            return .eof(
                id: value["id"]?.stringValue ?? "",
                stream: value["stream"]?.stringValue ?? "run"
            )
        case "ack":
            return .ack(
                action: value["action"]?.stringValue ?? "",
                ok: value["ok"]?.boolValue ?? false,
                error: value["error"]?.stringValue
            )
        case "pong":
            return .pong
        case "error":
            return .error(
                id: value["id"]?.stringValue,
                message: value["message"]?.stringValue ?? ""
            )
        default:
            return .unknown(op: op)
        }
    }
}

/// Client-to-server frames on `/ws`.
public struct WsClientFrame: Codable, Hashable, Sendable {
    public var op: String
    public var id: String?
    public var stream: String?
    public var runId: String?
    public var approvalId: String?
    public var decision: String?
    public var reason: String?
    public var afterSeq: UInt64?

    public init(
        op: String,
        id: String? = nil,
        stream: String? = nil,
        runId: String? = nil,
        approvalId: String? = nil,
        decision: String? = nil,
        reason: String? = nil,
        afterSeq: UInt64? = nil
    ) {
        self.op = op
        self.id = id
        self.stream = stream
        self.runId = runId
        self.approvalId = approvalId
        self.decision = decision
        self.reason = reason
        self.afterSeq = afterSeq
    }

    public static func subscribe(id: String, stream: String, runId: String? = nil, afterSeq: UInt64? = nil) -> WsClientFrame {
        WsClientFrame(op: "subscribe", id: id, stream: stream, runId: runId, afterSeq: afterSeq)
    }

    public static func unsubscribe(id: String) -> WsClientFrame {
        WsClientFrame(op: "unsubscribe", id: id)
    }

    public static func cancelRun(runId: String) -> WsClientFrame {
        WsClientFrame(op: "cancel_run", runId: runId)
    }

    public static func resolveApproval(approvalId: String, decision: RunDecision, reason: String? = nil) -> WsClientFrame {
        WsClientFrame(op: "resolve_approval", approvalId: approvalId, decision: decision.rawValue, reason: reason)
    }

    enum CodingKeys: String, CodingKey {
        case op, id, stream
        case runId = "run_id"
        case approvalId = "approval_id"
        case decision, reason
        case afterSeq = "after_seq"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(op, forKey: .op)
        try c.encodeIfPresent(id, forKey: .id)
        try c.encodeIfPresent(stream, forKey: .stream)
        try c.encodeIfPresent(runId, forKey: .runId)
        try c.encodeIfPresent(approvalId, forKey: .approvalId)
        try c.encodeIfPresent(decision, forKey: .decision)
        try c.encodeIfPresent(reason, forKey: .reason)
        try c.encodeIfPresent(afterSeq, forKey: .afterSeq)
    }
}

// MARK: - Errors

public enum ZenForgeError: Error, LocalizedError, Sendable {
    case invalidURL(String)
    case httpStatus(Int, String)
    case decoding(String)
    case transport(String)

    public var errorDescription: String? {
        switch self {
        case .invalidURL(let s): return "Invalid URL: \(s)"
        case .httpStatus(let code, let body): return "HTTP \(code): \(body)"
        case .decoding(let message): return "Decode error: \(message)"
        case .transport(let message): return "Transport error: \(message)"
        }
    }
}

// MARK: - JSONValue

/// Minimal heterogeneous JSON value so DTOs can keep unknown/typed payloads
/// (`kind`, `status`, `data`) while remaining `Codable`, `Hashable`, `Sendable`.
public enum JSONValue: Codable, Hashable, Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Int64.self) {
            self = .int(value)
        } else if let value = try? container.decode(Double.self) {
            self = .double(value)
        } else if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if let value = try? container.decode([JSONValue].self) {
            self = .array(value)
        } else if let value = try? container.decode([String: JSONValue].self) {
            self = .object(value)
        } else {
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "unsupported JSON value")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let value): try container.encode(value)
        case .int(let value): try container.encode(value)
        case .double(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        }
    }

    public subscript(key: String) -> JSONValue? {
        guard case .object(let object) = self else { return nil }
        return object[key]
    }

    public var stringValue: String? {
        if case .string(let value) = self { return value }
        return nil
    }

    public var boolValue: Bool? {
        if case .bool(let value) = self { return value }
        return nil
    }

    public var intValue: Int64? {
        switch self {
        case .int(let value): return value
        case .double(let value): return Int64(value)
        default: return nil
        }
    }

    public var doubleValue: Double? {
        switch self {
        case .double(let value): return value
        case .int(let value): return Double(value)
        default: return nil
        }
    }

    public var arrayValue: [JSONValue]? {
        if case .array(let value) = self { return value }
        return nil
    }

    public var objectValue: [String: JSONValue]? {
        if case .object(let value) = self { return value }
        return nil
    }

    public func decodeJSON<T: Decodable>(_ type: T.Type) throws -> T {
        let data = try JSONEncoder().encode(self)
        return try JSONDecoder().decode(type, from: data)
    }
}
