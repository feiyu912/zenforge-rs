import Foundation
import Observation

/// Connected client for one `zf-server` instance: REST calls plus a
/// self-healing multiplexed `/ws` stream.
@MainActor
@Observable
public final class ZenForgeClient {
    public let baseURL: URL
    public let tokenStore: any TokenStore

    public private(set) var wsConnected = false
    public private(set) var isPaired = false
    public var runs: [RunSummary] = []
    public var approvals: [ApprovalRequest] = []
    public private(set) var jobs: [JobRecord] = []
    public var bots: [BotDefinition] = []
    public var devices: [DeviceRecord] = []
    public var teams: [TeamRunRecord] = []
    public var artifacts: [ArtifactMeta] = []
    public var computerStatus: ComputerStatus? = nil
    public private(set) var runtimeConfig: RuntimeConfigView? = nil
    public private(set) var modelConfigView: ModelConfigView? = nil
    public private(set) var webConfigView: WebConfigView? = nil
    /// Active workspace root reported by `GET /config/runtime` (or set locally).
    public var currentWorkspace: String = ""
    public private(set) var liveStreams: [String: LiveRun] = [:]
    /// Installed skills + registered MCP servers (Extensions hub).
    public var skills: [SkillItem] = []
    /// Curated skill catalog surfaced in the Discover grid (`GET /skills` `catalog[]`).
    public var skillCatalog: [SkillCatalogItem] = []
    public var mcpServers: [McpServerItem] = []
    /// Curated MCP server presets surfaced in the Discover grid (`GET /mcp/servers` `presets[]`).
    public var mcpPresets: [McpPreset] = []
    /// Session-wide token counters accumulated from `model_response.usage`
    /// events so the composer can show a live meter.
    public private(set) var sessionInputTokens: Int = 0
    public private(set) var sessionOutputTokens: Int = 0
    /// Seqs of `model_response` events already folded into the session totals.
    @ObservationIgnored private var countedUsageSeqs: Set<UInt64> = []

    @ObservationIgnored private var session: URLSession
    @ObservationIgnored private var wsTask: URLSessionWebSocketTask?
    @ObservationIgnored private var receiveTask: Task<Void, Never>?
    @ObservationIgnored private var reconnectTask: Task<Void, Never>?
    @ObservationIgnored private var reconnectAttempt = 0
    @ObservationIgnored private var subscribedRuns: [String: UInt64] = [:]
    @ObservationIgnored private static let backoff: [Duration] = [.seconds(1), .seconds(2), .seconds(4), .seconds(10)]

    public struct LiveRun: Sendable, Equatable {
        public var runId: String
        public var events: [EventRecord] = []
        public var assistantText: String = ""
        public var images: [ArtifactImageRef] = []
        public var isEOF: Bool = false
        public var inputTokens: Int = 0
        public var outputTokens: Int = 0

        public var totalTokens: Int { inputTokens + outputTokens }
    }

    public init(baseURL: URL, tokenStore: any TokenStore, session: URLSession = .shared) {
        self.baseURL = baseURL
        self.tokenStore = tokenStore
        self.session = session
        self.isPaired = tokenStore.loadToken() != nil
    }

    public convenience init?(baseURLString: String, tokenStore: any TokenStore) {
        guard let url = URL(string: baseURLString) else { return nil }
        self.init(baseURL: url, tokenStore: tokenStore)
    }

    // MARK: - URLs

    /// `ws://host/ws?token=...` (`wss://` for `https://`).
    public func wsURL() -> URL? {
        makeURL(path: "/ws", queryToken: true, webSocket: true)
    }

    /// `/artifacts/<id>` plus `?token=` when paired.
    public func artifactURL(id: String) -> URL? {
        makeURL(path: "/artifacts/{}", pathParam: id, queryToken: true)
    }

    private func makeURL(path: String, pathParam: String? = nil, queryToken: Bool = false, webSocket: Bool = false) -> URL? {
        let resolvedPath = path.replacingOccurrences(of: "{}", with: pathParam ?? "")
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else { return nil }
        var basePath = components.path
        while basePath.hasSuffix("/") { basePath.removeLast() }
        components.path = basePath + resolvedPath
        if webSocket {
            components.scheme = components.scheme == "https" ? "wss" : "ws"
        }
        components.queryItems = queryToken ? tokenQueryItems() : nil
        return components.url
    }

    private func tokenQueryItems() -> [URLQueryItem]? {
        guard let token = tokenStore.loadToken(), !token.isEmpty else { return nil }
        return [URLQueryItem(name: "token", value: token)]
    }

    private func request(_ method: String, _ path: String, query: [URLQueryItem] = [], body: (some Encodable)? = Optional<Never>.none) throws -> URLRequest {
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            throw ZenForgeError.invalidURL(baseURL.absoluteString)
        }
        var basePath = components.path
        while basePath.hasSuffix("/") { basePath.removeLast() }
        components.path = basePath + path
        components.queryItems = query.isEmpty ? nil : query
        guard let url = components.url else { throw ZenForgeError.invalidURL(path) }
        var request = URLRequest(url: url)
        request.httpMethod = method
        if let token = tokenStore.loadToken(), !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONEncoder().encode(body)
        }
        return request
    }

    private func send<T: Decodable>(_ request: URLRequest, as type: T.Type) async throws -> T {
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            throw ZenForgeError.transport(error.localizedDescription)
        }
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let text = String(data: data, encoding: .utf8) ?? ""
            throw ZenForgeError.httpStatus(status, text)
        }
        do {
            return try JSONDecoder().decode(T.self, from: data)
        } catch {
            throw ZenForgeError.decoding("\(T.self): \(error)")
        }
    }

    /// For endpoints that answer `{"ok": true}` or similar — only the status matters.
    private func sendOK(_ request: URLRequest) async throws {
        _ = try await send(request, as: JSONValue.self)
    }

    private static func decodeID(_ value: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-_")
        return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
    }

    // MARK: - Runs

    public func listRuns() async throws -> [RunSummary] {
        struct Wrapper: Decodable { let runs: [RunSummary] }
        let wrapper = try await send(try request("GET", "/runs"), as: Wrapper.self)
        runs = wrapper.runs
        return wrapper.runs
    }

    public func createRun(prompt: String) async throws -> CreateRunResponse {
        struct Body: Encodable { let prompt: String }
        return try await send(try request("POST", "/runs", body: Body(prompt: prompt)), as: CreateRunResponse.self)
    }

    public func continueRun(runId: String, prompt: String) async throws -> CreateRunResponse {
        struct Body: Encodable { let prompt: String }
        return try await send(try request("POST", "/runs/\(Self.decodeID(runId))/messages", body: Body(prompt: prompt)), as: CreateRunResponse.self)
    }

    public func runHistory(runId: String) async throws -> RunHistory {
        try await send(try request("GET", "/runs/\(Self.decodeID(runId))/history"), as: RunHistory.self)
    }

    public func cancelRun(runId: String) async throws {
        try await sendOK(try request("POST", "/runs/\(Self.decodeID(runId))/cancel"))
    }

    // MARK: - Approvals

    public func listApprovals() async throws -> [ApprovalRequest] {
        struct Wrapper: Decodable { let approvals: [ApprovalRequest] }
        let wrapper = try await send(try request("GET", "/approvals"), as: Wrapper.self)
        approvals = wrapper.approvals
        return wrapper.approvals
    }

    public func resolveApproval(id: String, decision: RunDecision, reason: String? = nil) async throws {
        struct Body: Encodable {
            let decision: String
            let reason: String?
        }
        try await sendOK(try request("POST", "/approvals/\(Self.decodeID(id))", body: Body(decision: decision.rawValue, reason: reason)))
        approvals.removeAll { $0.id == id }
    }

    // MARK: - Bots

    public func listBots() async throws -> [BotDefinition] {
        struct Wrapper: Decodable { let bots: [BotDefinition] }
        let wrapper = try await send(try request("GET", "/bots"), as: Wrapper.self)
        bots = wrapper.bots
        return wrapper.bots
    }

    public func createBot(_ bot: CreateBotRequest) async throws -> BotDefinition {
        let created = try await send(try request("POST", "/bots", body: bot), as: BotDefinition.self)
        bots.removeAll { $0.id == created.id }
        bots.append(created)
        return created
    }

    public func toggleBot(id: String, enabled: Bool? = nil) async throws -> BotDefinition {
        struct Body: Encodable { let enabled: Bool? }
        let updated = try await send(try request("POST", "/bots/\(Self.decodeID(id))/toggle", body: Body(enabled: enabled)), as: BotDefinition.self)
        if let index = bots.firstIndex(where: { $0.id == id }) { bots[index] = updated } else { bots.append(updated) }
        return updated
    }

    public func triggerBot(id: String, prompt: String? = nil) async throws -> BotTriggerResponse {
        struct Body: Encodable { let prompt: String? }
        return try await send(try request("POST", "/bots/\(Self.decodeID(id))/trigger", body: Body(prompt: prompt)), as: BotTriggerResponse.self)
    }

    public func botActivity(id: String) async throws -> [BotActivity] {
        struct Wrapper: Decodable { let activity: [BotActivity] }
        return try await send(try request("GET", "/bots/\(Self.decodeID(id))/activity"), as: Wrapper.self).activity
    }

    /// Updates the editable fields of one bot (`POST /bots/{id}`).
    @discardableResult
    public func updateBot(
        id: String,
        name: String,
        description: String,
        instructions: String,
        scheduleSpec: String?,
        allowOverlap: Bool
    ) async throws -> BotDefinition {
        struct Body: Encodable {
            let name: String
            let description: String
            let instructions: String
            let schedule_spec: String?
            let allow_overlap: Bool
        }
        let trimmedSpec = scheduleSpec?.trimmingCharacters(in: .whitespacesAndNewlines)
        let body = Body(
            name: name.trimmingCharacters(in: .whitespacesAndNewlines),
            description: description,
            instructions: instructions,
            schedule_spec: (trimmedSpec?.isEmpty ?? true) ? "" : trimmedSpec,
            allow_overlap: allowOverlap
        )
        let updated = try await send(try request("POST", "/bots/\(Self.decodeID(id))", body: body), as: BotDefinition.self)
        if let index = bots.firstIndex(where: { $0.id == id }) { bots[index] = updated } else { bots.append(updated) }
        return updated
    }

    /// Lists the memory entries visible in one project scope
    /// (`GET /memories?scope=project&project=<namespace>`).
    public func listBotMemories(namespace: String) async throws -> [MemoryEntry] {
        struct Wrapper: Decodable { let memories: [MemoryEntry] }
        let query = [
            URLQueryItem(name: "scope", value: "project"),
            URLQueryItem(name: "project", value: namespace),
        ]
        return try await send(try request("GET", "/memories", query: query), as: Wrapper.self).memories
    }

    // MARK: - Devices & Pairing

    public func startPairing() async throws -> PairingStartResponse {
        struct Empty: Encodable {}
        return try await send(try request("POST", "/pairing/start", body: Empty()), as: PairingStartResponse.self)
    }

    public func completePairing(code: String, deviceName: String) async throws -> PairingCompleteResponse {
        struct Body: Encodable {
            let code: String
            let device_name: String
        }
        let response = try await send(
            try request("POST", "/pairing/complete", body: Body(code: code, device_name: deviceName)),
            as: PairingCompleteResponse.self
        )
        try tokenStore.saveToken(response.token)
        isPaired = true
        return response
    }

    public func listDevices() async throws -> [DeviceRecord] {
        struct Wrapper: Decodable { let devices: [DeviceRecord] }
        let wrapper = try await send(try request("GET", "/devices"), as: Wrapper.self)
        devices = wrapper.devices
        return wrapper.devices
    }

    public func revokeDevice(id: String) async throws {
        try await sendOK(try request("DELETE", "/devices/\(Self.decodeID(id))"))
        devices.removeAll { $0.id == id }
    }

    public func signOut() throws {
        try tokenStore.deleteToken()
        isPaired = false
        disconnect()
    }

    // MARK: - Config

    public func modelConfig() async throws -> ModelConfigView {
        let view = try await send(try request("GET", "/config/model"), as: ModelConfigView.self)
        modelConfigView = view
        return view
    }

    public func webConfig() async throws -> WebConfigView {
        let view = try await send(try request("GET", "/config/web"), as: WebConfigView.self)
        webConfigView = view
        return view
    }

    public func testWebSearch(query: String? = nil) async throws -> WebProbeResult {
        struct Body: Encodable { let query: String? }
        return try await send(try request("POST", "/config/web/test", body: Body(query: query)), as: WebProbeResult.self)
    }

    /// Switches the active model profile (`POST /config/model` `{active_profile}`).
    @discardableResult
    public func activateModelProfile(id: String) async throws -> ModelConfigView {
        struct Body: Encodable { let active_profile: String }
        let view = try await send(try request("POST", "/config/model", body: Body(active_profile: id)), as: ModelConfigView.self)
        modelConfigView = view
        return view
    }

    /// Adds or updates one profile while keeping every other stored profile
    /// intact, then activates it (`POST /config/model` with the full
    /// `profiles` array). A blank `apiKey` keeps the stored key.
    @discardableResult
    public func saveModelProfile(
        id: String? = nil,
        name: String,
        provider: String,
        baseUrl: String,
        model: String,
        apiKey: String = ""
    ) async throws -> ModelConfigView {
        let current = (try? await modelConfig()) ?? modelConfigView ?? ModelConfigView(
            provider: "fake", baseUrl: "", model: "", apiKeySet: false
        )
        let profileID = (id?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false ? id! : nil)
            ?? Self.makeProfileID(name: name, model: model)
        struct ProfileBody: Encodable {
            let id: String
            let name: String
            let provider: String
            let base_url: String
            let model: String
            let api_key: String?
        }
        struct Body: Encodable {
            let profiles: [ProfileBody]
            let active_profile: String
        }
        var profiles: [ProfileBody] = current.profiles.map { existing in
            if existing.id == profileID {
                return ProfileBody(
                    id: profileID,
                    name: name.isEmpty ? existing.name : name,
                    provider: provider.isEmpty ? existing.provider : provider,
                    base_url: baseUrl,
                    model: model.isEmpty ? existing.model : model,
                    api_key: apiKey.isEmpty ? nil : apiKey
                )
            }
            return ProfileBody(
                id: existing.id,
                name: existing.name,
                provider: existing.provider,
                base_url: existing.baseUrl,
                model: existing.model,
                api_key: nil
            )
        }
        if !profiles.contains(where: { $0.id == profileID }) {
            profiles.append(ProfileBody(
                id: profileID,
                name: name.isEmpty ? profileID : name,
                provider: provider,
                base_url: baseUrl,
                model: model,
                api_key: apiKey.isEmpty ? nil : apiKey
            ))
        }
        let view = try await send(
            try request("POST", "/config/model", body: Body(profiles: profiles, active_profile: profileID)),
            as: ModelConfigView.self
        )
        modelConfigView = view
        return view
    }

    /// Sets and persists the reasoning effort (`auto`/`low`/`medium`/`high`).
    @discardableResult
    public func setReasoningEffort(_ effort: String) async throws -> ModelConfigView {
        struct Body: Encodable { let reasoning_effort: String }
        let view = try await send(try request("POST", "/config/model", body: Body(reasoning_effort: effort)), as: ModelConfigView.self)
        modelConfigView = view
        return view
    }

    /// Probes the active model profile (or one named profile) and measures
    /// round-trip latency (`POST /config/model/test`).
    public func testModelConfig(profileId: String? = nil) async throws -> ModelProbeResult {
        struct Body: Encodable { let profile_id: String? }
        let started = Date()
        let result = try await send(
            try request("POST", "/config/model/test", body: Body(profile_id: profileId)),
            as: ModelProbeResult.self
        )
        if result.latencyMs == nil {
            return ModelProbeResult(
                ok: result.ok,
                latencyMs: UInt64(max(0, Date().timeIntervalSince(started) * 1000)),
                error: result.error,
                reply: result.reply
            )
        }
        return result
    }

    /// Persists the web-search configuration (`POST /config/web`). Blank API
    /// keys keep the stored values on the server.
    @discardableResult
    public func saveWebConfig(
        searxngUrl: String,
        jinaFallback: Bool,
        rrfMerge: Bool,
        exaKey: String = "",
        tavilyKey: String = "",
        braveKey: String = ""
    ) async throws -> WebConfigView {
        struct Body: Encodable {
            let searxng_url: String
            let jina_fallback: Bool
            let rrf_merge: Bool
            let exa_api_key: String?
            let tavily_api_key: String?
            let brave_api_key: String?
        }
        let body = Body(
            searxng_url: searxngUrl,
            jina_fallback: jinaFallback,
            rrf_merge: rrfMerge,
            exa_api_key: exaKey.isEmpty ? nil : exaKey,
            tavily_api_key: tavilyKey.isEmpty ? nil : tavilyKey,
            brave_api_key: braveKey.isEmpty ? nil : braveKey
        )
        let view = try await send(try request("POST", "/config/web", body: body), as: WebConfigView.self)
        webConfigView = view
        return view
    }

    private static func makeProfileID(name: String, model: String) -> String {
        let base = [name, model]
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .first(where: { !$0.isEmpty }) ?? "profile"
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_"))
        let slug = String(base.lowercased().unicodeScalars.map { allowed.contains($0) ? Character($0) : "-" })
            .trimmingCharacters(in: CharacterSet(charactersIn: "-"))
        let suffix = String(UUID().uuidString.prefix(4)).lowercased()
        return "\(slug.isEmpty ? "profile" : slug)-\(suffix)"
    }

    // MARK: - Runtime configuration (workspace / sandbox / approval)

    public func fetchRuntimeConfig() async throws -> RuntimeConfigView {
        let config = try await send(try request("GET", "/config/runtime"), as: RuntimeConfigView.self)
        applyRuntimeConfig(config)
        return config
    }

    /// `POST /config/runtime` with `{"workspace_root": path}`; updates
    /// `currentWorkspace` and returns the refreshed runtime configuration.
    @discardableResult
    public func setWorkspace(_ path: String) async throws -> RuntimeConfigView {
        struct Body: Encodable { let workspace_root: String }
        let config = try await send(
            try request("POST", "/config/runtime", body: Body(workspace_root: path)),
            as: RuntimeConfigView.self
        )
        applyRuntimeConfig(config)
        return config
    }

    /// Known workspaces: the active one plus every workspace referenced by a
    /// run, deduplicated while preserving first-seen order.
    public var knownWorkspaces: [String] {
        var seen = Set<String>()
        var result: [String] = []
        for path in [currentWorkspace] + runs.compactMap(\.workspace) {
            let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, seen.insert(trimmed).inserted else { continue }
            result.append(trimmed)
        }
        return result
    }

    public static func workspaceName(of path: String) -> String {
        let trimmed = path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else { return path.isEmpty ? "No Workspace" : path }
        return URL(fileURLWithPath: path).lastPathComponent
    }

    private func applyRuntimeConfig(_ config: RuntimeConfigView) {
        runtimeConfig = config
        if !config.workspaceRoot.isEmpty { currentWorkspace = config.workspaceRoot }
    }

    // MARK: - Extensions (Skills & MCP)

    public func listSkills() async throws -> [SkillItem] {
        struct Wrapper: Decodable {
            let skills: [SkillItem]
            let catalog: [SkillCatalogItem]?
        }
        let wrapper = try await send(try request("GET", "/skills"), as: Wrapper.self)
        skills = wrapper.skills
        if let catalog = wrapper.catalog, !catalog.isEmpty {
            skillCatalog = catalog
        }
        return wrapper.skills
    }

    /// Creates a `SKILL.md` on the server from a name, description and body.
    @discardableResult
    public func createSkill(name: String, description: String, body: String) async throws -> SkillItem {
        struct Body: Encodable {
            let name: String
            let description: String
            let content: String
        }
        let item = try await send(
            try request("POST", "/skills", body: Body(name: name, description: description, content: body)),
            as: SkillItem.self
        )
        if let index = skills.firstIndex(where: { $0.name == item.name }) {
            skills[index] = item
        } else {
            skills.append(item)
        }
        return item
    }

    /// Installs a skill from a git repository URL on the server.
    @discardableResult
    public func installSkill(gitUrl: String) async throws -> SkillItem {
        struct Body: Encodable { let git_url: String }
        let item = try await send(
            try request("POST", "/skills/install", body: Body(git_url: gitUrl)),
            as: SkillItem.self
        )
        if let index = skills.firstIndex(where: { $0.name == item.name }) {
            skills[index] = item
        } else {
            skills.append(item)
        }
        return item
    }

    public func deleteSkill(name: String) async throws {
        try await sendOK(try request("DELETE", "/skills/\(Self.decodeID(name))"))
        skills.removeAll { $0.name == name }
    }

    public func listMcpServers() async throws -> [McpServerItem] {
        struct Wrapper: Decodable {
            let servers: [McpServerItem]
            let presets: [McpPreset]?
        }
        let wrapper = try await send(try request("GET", "/mcp/servers"), as: Wrapper.self)
        mcpServers = wrapper.servers
        if let presets = wrapper.presets, !presets.isEmpty {
            mcpPresets = presets
        }
        return wrapper.servers
    }

    /// Registers one stdio MCP server (custom command or a one-click preset).
    @discardableResult
    public func addMcpServer(
        name: String,
        command: String,
        args: [String] = [],
        enabled: Bool = true
    ) async throws -> McpServerItem {
        struct Body: Encodable {
            let name: String
            let command: String
            let args: [String]
            let enabled: Bool
        }
        let item = try await send(
            try request("POST", "/mcp/servers", body: Body(name: name, command: command, args: args, enabled: enabled)),
            as: McpServerItem.self
        )
        if let index = mcpServers.firstIndex(where: { $0.id == item.id || $0.name == item.name }) {
            mcpServers[index] = item
        } else {
            mcpServers.append(item)
        }
        return item
    }

    public func deleteMcpServer(id: String) async throws {
        try await sendOK(try request("DELETE", "/mcp/servers/\(Self.decodeID(id))"))
        mcpServers.removeAll { $0.id == id }
    }

    // MARK: - Teams

    public func listTeams() async throws -> [TeamRunRecord] {
        struct Wrapper: Decodable { let teams: [TeamRunRecord] }
        let wrapper = try await send(try request("GET", "/teams"), as: Wrapper.self)
        teams = wrapper.teams
        return wrapper.teams
    }

    public func runTeam(
        tasks: [TeamTaskSpecInput],
        maxConcurrency: Int? = nil,
        teamMaxTokens: UInt64? = nil
    ) async throws -> TeamRunRecord {
        struct Body: Encodable {
            let tasks: [TeamTaskSpecInput]
            let max_concurrency: Int?
            let team_max_tokens: UInt64?
        }
        let body = Body(tasks: tasks, max_concurrency: maxConcurrency, team_max_tokens: teamMaxTokens)
        let record = try await send(try request("POST", "/teams/run", body: body), as: TeamRunRecord.self)
        teams.removeAll { $0.teamId == record.teamId }
        teams.insert(record, at: 0)
        return record
    }

    // MARK: - Artifacts

    public func listArtifacts() async throws -> [ArtifactMeta] {
        struct Wrapper: Decodable { let artifacts: [ArtifactMeta] }
        let wrapper = try await send(try request("GET", "/artifacts"), as: Wrapper.self)
        artifacts = wrapper.artifacts
        return wrapper.artifacts
    }

    // MARK: - Desktop / browser control

    public func fetchComputerStatus() async throws -> ComputerStatus {
        let status = try await send(try request("GET", "/computer/status"), as: ComputerStatus.self)
        computerStatus = status
        return status
    }

    public func killComputer() async throws -> ComputerStatus {
        let status = try await send(try request("POST", "/computer/kill"), as: ComputerStatus.self)
        computerStatus = status
        return status
    }

    public func resumeComputer() async throws -> ComputerStatus {
        let status = try await send(try request("POST", "/computer/resume"), as: ComputerStatus.self)
        computerStatus = status
        return status
    }

    /// Triggers a desktop screenshot on the server, which stores it as an
    /// artifact, then refreshes `artifacts`.
    public func captureDesktopScreenshot() async throws -> [ArtifactMeta] {
        struct Empty: Encodable {}
        _ = try await sendOK(try request("POST", "/computer/screenshot", body: Empty()))
        return try await listArtifacts()
    }

    // MARK: - Live stream helpers

    public func liveRun(_ runId: String) -> LiveRun? {
        liveStreams["sub-run-\(runId)"]
    }

    /// True while the run has a live subscription and has not reached EOF.
    public func isStreaming(_ runId: String) -> Bool {
        guard let live = liveRun(runId) else { return false }
        return !live.isEOF
    }

    /// Subscribes to `runId` (only if still running) and returns the persisted history.
    @discardableResult
    public func openRun(_ runId: String) async throws -> RunHistory {
        let history = try await runHistory(runId: runId)
        if history.status == "running" {
            subscribeRun(runId: runId, afterSeq: liveRun(runId)?.events.last?.seq)
        } else if var live = liveStreams["sub-run-\(runId)"] {
            live.isEOF = true
            liveStreams["sub-run-\(runId)"] = live
        }
        return history
    }

    // MARK: - WebSocket

    /// Opens the multiplexed socket, resubscribes known runs, and arrives at
    /// `sub-approvals`/`sub-jobs`, reconnecting with 1s→2s→4s→10s backoff.
    public func connect() {
        guard reconnectTask == nil, wsTask == nil, let url = wsURL() else { return }
        let task = session.webSocketTask(with: url)
        wsTask = task
        task.resume()
        wsConnected = true
        receiveTask = Task { [weak self] in
            await self?.receiveLoop(task)
        }
    }

    public func disconnect() {
        reconnectTask?.cancel()
        reconnectTask = nil
        receiveTask?.cancel()
        receiveTask = nil
        wsTask?.cancel(with: .normalClosure, reason: nil)
        wsTask = nil
        wsConnected = false
        reconnectAttempt = 0
    }

    /// Subscribes to one run's event stream (deduped by subscription id).
    public func subscribeRun(runId: String, afterSeq: UInt64? = nil) {
        let id = "sub-run-\(runId)"
        subscribedRuns[runId] = afterSeq ?? subscribedRuns[runId] ?? 0
        liveStreams[id] = LiveRun(runId: runId)
        sendFrame(.subscribe(id: id, stream: "run", runId: runId, afterSeq: afterSeq))
    }

    public func unsubscribeRun(runId: String) {
        let id = "sub-run-\(runId)"
        subscribedRuns.removeValue(forKey: runId)
        liveStreams.removeValue(forKey: id)
        sendFrame(.unsubscribe(id: id))
    }

    private func receiveLoop(_ task: URLSessionWebSocketTask) async {
        while !Task.isCancelled {
            do {
                let message = try await task.receive()
                guard wsTask === task else { return }
                switch message {
                case .string(let text):
                    await handleFrame(text)
                case .data(let data):
                    if let text = String(data: data, encoding: .utf8) { await handleFrame(text) }
                @unknown default:
                    break
                }
            } catch {
                guard wsTask === task else { return }
                wsTask = nil
                wsConnected = false
                scheduleReconnect()
                return
            }
        }
    }

    private func handleFrame(_ text: String) async {
        guard let frame = try? WsServerFrame(jsonString: text) else { return }
        switch frame {
        case .ready(_, let streams):
            wsConnected = true
            reconnectAttempt = 0
            if streams.contains("approvals") {
                sendFrame(.subscribe(id: "sub-approvals", stream: "approvals"))
            }
            if streams.contains("jobs") {
                sendFrame(.subscribe(id: "sub-jobs", stream: "jobs"))
            }
            for (runId, seq) in subscribedRuns {
                sendFrame(.subscribe(id: "sub-run-\(runId)", stream: "run", runId: runId, afterSeq: seq))
            }
        case .event(let id, _, _, let record):
            guard var live = liveStreams[id] else { return }
            if !live.events.contains(where: { $0.seq == record.seq }) {
                live.events.append(record)
                if record.type == "model_delta" {
                    if let chunk = record.raw["content"]?.stringValue, !chunk.isEmpty {
                        live.assistantText += chunk
                        live.images = parseArtifactImages(from: live.assistantText)
                    }
                } else if record.type == "model_response" {
                    if let full = record.raw["content"]?.stringValue, !full.isEmpty {
                        live.assistantText = full
                        live.images = parseArtifactImages(from: live.assistantText)
                    }
                } else if record.type == "run_completed" {
                    if live.assistantText.isEmpty, let full = record.raw["content"]?.stringValue, !full.isEmpty {
                        live.assistantText = full
                        live.images = parseArtifactImages(from: live.assistantText)
                    }
                }
                if record.type == "model_response", let (input, output) = Self.usageTokens(from: record) {
                    live.inputTokens += input
                    live.outputTokens += output
                    if countedUsageSeqs.insert(record.seq).inserted {
                        sessionInputTokens += input
                        sessionOutputTokens += output
                    }
                }
                if let output = record.raw["output"]?.stringValue, !output.isEmpty {
                    for ref in parseArtifactImages(from: output) where !live.images.contains(ref) {
                        live.images.append(ref)
                    }
                }
                if record.isTerminal {
                    live.isEOF = true
                    Task { [weak self] in _ = try? await self?.listRuns() }
                }
            }
            liveStreams[id] = live
        case .snapshot(_, let stream, let data):
            switch stream {
            case "approvals":
                if let decoded = try? data.decodeJSON([ApprovalRequest].self) { approvals = decoded }
            case "jobs":
                if let decoded = try? data.decodeJSON([JobRecord].self) { jobs = decoded }
            default:
                break
            }
        case .eof(let id, _):
            if var live = liveStreams[id] {
                live.isEOF = true
                liveStreams[id] = live
                subscribedRuns.removeValue(forKey: live.runId)
            }
            sendFrame(.unsubscribe(id: id))
        case .ack, .pong, .error, .unknown:
            break
        }
    }

    /// Pulls `(input_tokens, output_tokens)` out of a `model_response` event's
    /// optional `usage` object. `None` when the provider reported no usage.
    static func usageTokens(from record: EventRecord) -> (input: Int, output: Int)? {
        guard let usage = record.raw["usage"] else { return nil }
        let input = Int(usage["input_tokens"]?.intValue ?? 0)
        let output = Int(usage["output_tokens"]?.intValue ?? 0)
        guard input > 0 || output > 0 else { return nil }
        return (input, output)
    }

    public var sessionTotalTokens: Int { sessionInputTokens + sessionOutputTokens }

    /// Compact token-meter label (`12.4k tok`, `850 tok`) for the composer.
    public var formattedSessionTokens: String {
        let total = sessionTotalTokens
        if total >= 1_000_000 { return String(format: "%.1fM tok", Double(total) / 1_000_000) }
        if total >= 1_000 { return String(format: "%.1fk tok", Double(total) / 1_000) }
        return "\(total) tok"
    }

    public func resetSessionTokens() {
        sessionInputTokens = 0
        sessionOutputTokens = 0
        countedUsageSeqs.removeAll()
    }

    private func sendFrame(_ frame: WsClientFrame) {
        guard let wsTask, wsConnected else { return }
        guard let data = try? JSONEncoder().encode(frame),
              let text = String(data: data, encoding: .utf8) else { return }
        wsTask.send(.string(text)) { _ in }
    }

    private func scheduleReconnect() {
        guard reconnectTask == nil else { return }
        let delay = Self.backoff[min(reconnectAttempt, Self.backoff.count - 1)]
        reconnectAttempt += 1
        reconnectTask = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard let self, !Task.isCancelled else { return }
            self.reconnectTask = nil
            self.connect()
        }
    }
}
