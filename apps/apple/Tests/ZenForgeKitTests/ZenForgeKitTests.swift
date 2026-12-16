import Foundation
import XCTest
@testable import ZenForgeKit

final class ZenForgeKitTests: XCTestCase {
    @MainActor
    func testWsServerFrameDecoding() throws {
        let ready = try WsServerFrame(jsonString: #"{"op":"ready","protocol":"zenforge-ws-mux/1","streams":["run","approvals","jobs"]}"#)
        XCTAssertEqual(ready, .ready(protocolVersion: "zenforge-ws-mux/1", streams: ["run", "approvals", "jobs"]))

        let event = try WsServerFrame(jsonString: #"{"op":"event","id":"sub-run-abc","stream":"run","run_id":"abc","data":{"seq":3,"ts":"2026-12-15T10:00:00Z","type":"model_delta","content":"hello"}}"#)
        guard case .event(let id, let stream, let runId, let record) = event else {
            return XCTFail("expected .event, got \(event)")
        }
        XCTAssertEqual(id, "sub-run-abc")
        XCTAssertEqual(stream, "run")
        XCTAssertEqual(runId, "abc")
        XCTAssertEqual(record.seq, 3)
        XCTAssertEqual(record.type, "model_delta")
        XCTAssertEqual(record.delta, "hello")
        XCTAssertFalse(record.isTerminal)

        let snapshot = try WsServerFrame(jsonString: #"{"op":"snapshot","id":"sub-approvals","stream":"approvals","data":[{"id":"ap-1","run_id":"r-1","kind":{"type":"shell_command","command":"ls"},"reason":"needs shell","created_at":"2026-12-15T10:00:00Z"}]}"#)
        guard case .snapshot(let snapshotId, let snapshotStream, let data) = snapshot else {
            return XCTFail("expected .snapshot, got \(snapshot)")
        }
        XCTAssertEqual(snapshotId, "sub-approvals")
        XCTAssertEqual(snapshotStream, "approvals")
        let approvals = try data.decodeJSON([ApprovalRequest].self)
        XCTAssertEqual(approvals.count, 1)
        XCTAssertEqual(approvals[0].runId, "r-1")
        XCTAssertEqual(approvals[0].kindType, "shell_command")
        XCTAssertEqual(approvals[0].kind["command"]?.stringValue, "ls")

        XCTAssertEqual(try WsServerFrame(jsonString: #"{"op":"eof","id":"sub-run-abc","stream":"run"}"#), .eof(id: "sub-run-abc", stream: "run"))
        XCTAssertEqual(try WsServerFrame(jsonString: #"{"op":"ack","action":"resolve_approval","ok":true,"approval_id":"ap-1","error":null}"#), .ack(action: "resolve_approval", ok: true, error: nil))
        XCTAssertEqual(try WsServerFrame(jsonString: #"{"op":"error","id":"sub-x","message":"unknown stream"}"#), .error(id: "sub-x", message: "unknown stream"))

        let terminal = try WsServerFrame(jsonString: #"{"op":"event","id":"sub-run-abc","stream":"run","run_id":"abc","data":{"seq":9,"ts":"2026-12-15T10:00:09Z","type":"run_completed","content":"done"}}"#)
        guard case .event(_, _, _, let finalRecord) = terminal else { return XCTFail("expected terminal event") }
        XCTAssertTrue(finalRecord.isTerminal)
        XCTAssertEqual(finalRecord.content, "done")
    }

    @MainActor
    func testBotDefinitionAndPairingDecoding() throws {
        let botJSON = #"{"id":"bot_1","name":"Watcher","description":"d","instructions":"i","created_at":"2026-12-15T10:00:00Z","updated_at":"2026-12-15T10:00:01Z"}"#
        let bot = try JSONDecoder().decode(BotDefinition.self, from: Data(botJSON.utf8))
        XCTAssertEqual(bot.id, "bot_1")
        XCTAssertEqual(bot.memoryNamespace, "bot_1")
        XCTAssertEqual(bot.timezone, "UTC")
        XCTAssertTrue(bot.enabled)
        XCTAssertFalse(bot.allowOverlap)
        XCTAssertNil(bot.scheduleSpec)

        let pairingJSON = #"{"device":{"id":"dev_1","name":"My Mac","created_at":"2026-12-15T10:00:00Z"},"token":"secret-token"}"#
        let pairing = try JSONDecoder().decode(PairingCompleteResponse.self, from: Data(pairingJSON.utf8))
        XCTAssertEqual(pairing.device.id, "dev_1")
        XCTAssertEqual(pairing.device.name, "My Mac")
        XCTAssertEqual(pairing.token, "secret-token")
    }

    func testPairingStartDecodesOptionalLanIp() throws {
        let withLan = try JSONDecoder().decode(
            PairingStartResponse.self,
            from: Data(#"{"code":"123456","expires_at":"2026-12-15T10:05:00Z","pair_path":"/#pair=123456","lan_ip":"192.168.1.10"}"#.utf8)
        )
        XCTAssertEqual(withLan.code, "123456")
        XCTAssertEqual(withLan.pairPath, "/#pair=123456")
        XCTAssertEqual(withLan.lanIp, "192.168.1.10")

        let legacy = try JSONDecoder().decode(
            PairingStartResponse.self,
            from: Data(#"{"code":"654321","expires_at":"2026-12-15T10:05:00Z","pair_path":"/#pair=654321"}"#.utf8)
        )
        XCTAssertEqual(legacy.code, "654321")
        XCTAssertNil(legacy.lanIp)
    }

    func testParsePairingQRPayload() {
        let http = parsePairingQRPayload("http://192.168.1.10:8787/#pair=123456")
        XCTAssertEqual(http?.serverURL, "http://192.168.1.10:8787")
        XCTAssertEqual(http?.code, "123456")

        let https = parsePairingQRPayload("https://zf.example/#pair=654321")
        XCTAssertEqual(https?.serverURL, "https://zf.example")
        XCTAssertEqual(https?.code, "654321")

        let withPath = parsePairingQRPayload("http://192.168.1.10:8787/app/#pair=111111")
        XCTAssertEqual(withPath?.serverURL, "http://192.168.1.10:8787/app")
        XCTAssertEqual(withPath?.code, "111111")

        let padded = parsePairingQRPayload("  http://10.0.0.5:8787/#pair=000042\n")
        XCTAssertEqual(padded?.serverURL, "http://10.0.0.5:8787")
        XCTAssertEqual(padded?.code, "000042")

        let custom = parsePairingQRPayload("zenforge://pair?url=http%3A%2F%2F192.168.1.10%3A8787&code=246810")
        XCTAssertEqual(custom?.serverURL, "http://192.168.1.10:8787")
        XCTAssertEqual(custom?.code, "246810")

        let customWithPath = parsePairingQRPayload("zenforge://pair?url=https%3A%2F%2Fzf.example%2Fapp&code=135790")
        XCTAssertEqual(customWithPath?.serverURL, "https://zf.example/app")
        XCTAssertEqual(customWithPath?.code, "135790")

        let invalid = [
            "",
            "hello world",
            "http://192.168.1.10:8787/",
            "http://192.168.1.10:8787/#pair=12345",
            "http://192.168.1.10:8787/#pair=1234567",
            "http://192.168.1.10:8787/#pair=abcdef",
            "ftp://192.168.1.10:8787/#pair=123456",
            "#pair=123456",
            "zenforge://pair?url=http%3A%2F%2F192.168.1.10%3A8787&code=abc",
            "zenforge://pair?url=&code=123456",
            "zenforge://pair?code=123456",
            "zenforge://other?url=http%3A%2F%2Fh&code=123456",
        ]
        for raw in invalid {
            XCTAssertNil(parsePairingQRPayload(raw), "expected nil for \(raw)")
        }
    }

    @MainActor
    func testRunHistoryAndConfigViews() throws {
        let summaryJSON = #"{"run_id":"r1","title":"Hi","status":"running","seq":4,"turn_count":2,"workspace":"/tmp","workspace_name":"tmp"}"#
        let summary = try JSONDecoder().decode(RunSummary.self, from: Data(summaryJSON.utf8))
        XCTAssertEqual(summary.runId, "r1")
        XCTAssertEqual(summary.turnCount, 2)

        let historyJSON = #"{"run_id":"r1","title":"Hi","status":"completed","last_seq":4,"turn_count":2,"workspace":null,"workspace_name":null,"messages":[{"role":"user","content":"hey"},{"role":"assistant","content":"yo"}]}"#
        let history = try JSONDecoder().decode(RunHistory.self, from: Data(historyJSON.utf8))
        XCTAssertEqual(history.messages.map(\.role), ["user", "assistant"])
        XCTAssertNil(history.workspace)

        let modelJSON = #"{"provider":"openai","base_url":"https://api.example","model":"gpt","api_key_set":true,"active_profile":"default","reasoning_effort":"medium"}"#
        let model = try JSONDecoder().decode(ModelConfigView.self, from: Data(modelJSON.utf8))
        XCTAssertEqual(model.baseUrl, "https://api.example")
        XCTAssertTrue(model.apiKeySet)

        let webJSON = #"{"searxng_url":"https://searx.example","jina_fallback":false,"rrf_merge":true,"exa_api_key_set":false,"tavily_api_key_set":false,"brave_api_key_set":false}"#
        let web = try JSONDecoder().decode(WebConfigView.self, from: Data(webJSON.utf8))
        XCTAssertEqual(web.searxngUrl, "https://searx.example")
        XCTAssertTrue(web.rrfMerge)
    }

    @MainActor
    func testRuntimeConfigDecodingAndWorkspaceHelpers() throws {
        let cfgJSON = #"{"workspace_root":"/Users/me/projects/zenforge-rs","sandbox_mode":"workspace_write","approval_mode":"ask"}"#
        let cfg = try JSONDecoder().decode(RuntimeConfigView.self, from: Data(cfgJSON.utf8))
        XCTAssertEqual(cfg.workspaceRoot, "/Users/me/projects/zenforge-rs")
        XCTAssertEqual(cfg.sandboxMode, "workspace_write")
        XCTAssertEqual(cfg.approvalMode, "ask")
        XCTAssertEqual(cfg.workspaceName, "zenforge-rs")

        let client = ZenForgeClient(baseURL: URL(string: "http://127.0.0.1:8787")!, tokenStore: InMemoryTokenStore(token: "t"))
        XCTAssertEqual(client.knownWorkspaces, [])
        client.currentWorkspace = "/Users/me/projects/zenforge-rs"
        client.runs = [
            RunSummary(runId: "r1", title: "a", status: "completed", seq: 1, turnCount: 1, workspace: "/Users/me/projects/zenforge-rs"),
            RunSummary(runId: "r2", title: "b", status: "completed", seq: 2, turnCount: 1, workspace: "/Users/me/projects/other"),
            RunSummary(runId: "r3", title: "c", status: "completed", seq: 3, turnCount: 1, workspace: nil),
        ]
        XCTAssertEqual(client.knownWorkspaces, ["/Users/me/projects/zenforge-rs", "/Users/me/projects/other"])
        XCTAssertEqual(ZenForgeClient.workspaceName(of: "/Users/me/projects/zenforge-rs"), "zenforge-rs")
        XCTAssertEqual(ZenForgeClient.workspaceName(of: "/"), "/")
    }

    @MainActor
    func testArtifactImagesParsing() {
        let text = "Took a screenshot: [artifact:image id=art_1 url=/artifacts/art_1 mime=image/png bytes=24][artifact:image id=art_2 url=/artifacts/art_2 mime=image/jpeg bytes=10] source=shot://desktop/1"
        let refs = parseArtifactImages(from: text)
        XCTAssertEqual(refs.count, 2)
        XCTAssertEqual(refs[0], ArtifactImageRef(id: "art_1", url: "/artifacts/art_1", mime: "image/png", bytes: 24))
        XCTAssertEqual(refs[1], ArtifactImageRef(id: "art_2", url: "/artifacts/art_2", mime: "image/jpeg", bytes: 10))

        let mixed = "[artifact:file id=art_9 url=/artifacts/art_9 mime=application/pdf bytes=5] and [artifact:image id=art_7]"
        XCTAssertEqual(mixed.parseArtifactImages(), [ArtifactImageRef(id: "art_7", url: "/artifacts/art_7", mime: "image/*", bytes: 0)])
        XCTAssertTrue("no artifacts here".parseArtifactImages().isEmpty)
    }

    @MainActor
    func testTeamRunRecordDecoding() throws {
        let json = #"""
        {"team_id":"team","created_at":"2026-12-15T10:00:00Z","status":"completed","total_tokens":1234,
         "results":[{"task_id":"research","role":"researcher","status":"succeeded","summary":"found sources","error":null,"tokens_used":500,"duration_ms":1200}],
         "board_messages":[{"id":1,"team_id":"team","from":"researcher","to":null,"kind":"result","body":"done","created_at":"2026-12-15T10:00:05Z"}]}
        """#
        let record = try JSONDecoder().decode(TeamRunRecord.self, from: Data(json.utf8))
        XCTAssertEqual(record.teamId, "team")
        XCTAssertEqual(record.status, "completed")
        XCTAssertEqual(record.totalTokens, 1234)
        XCTAssertEqual(record.results.count, 1)
        XCTAssertEqual(record.results[0].taskId, "research")
        XCTAssertEqual(record.results[0].status, "succeeded")
        XCTAssertEqual(record.results[0].tokensUsed, 500)
        XCTAssertEqual(record.results[0].durationMs, 1200)
        XCTAssertNil(record.results[0].error)
        XCTAssertEqual(record.boardMessages.count, 1)
        XCTAssertEqual(record.boardMessages[0].id, "1")
        XCTAssertEqual(record.boardMessages[0].from, "researcher")
        XCTAssertNil(record.boardMessages[0].to)
        XCTAssertEqual(record.boardMessages[0].kind, "result")
        XCTAssertNil(record.error)
    }

    @MainActor
    func testComputerStatusDecoding() throws {
        let json = #"{"enabled":true,"killed":false,"browser_enabled":true,"platform":"macos"}"#
        let status = try JSONDecoder().decode(ComputerStatus.self, from: Data(json.utf8))
        XCTAssertTrue(status.enabled)
        XCTAssertFalse(status.killed)
        XCTAssertTrue(status.browserEnabled)
        XCTAssertEqual(status.platform, "macos")
    }

    @MainActor
    func testInMemoryTokenStoreRoundtrip() throws {
        let store = InMemoryTokenStore()
        XCTAssertNil(store.loadToken())
        try store.saveToken("tok-1")
        XCTAssertEqual(store.loadToken(), "tok-1")
        try store.saveToken("tok-2")
        XCTAssertEqual(store.loadToken(), "tok-2")
        try store.deleteToken()
        XCTAssertNil(store.loadToken())
    }

    @MainActor
    func testWsURLAndArtifactURLBuildWithToken() {
        let http = ZenForgeClient(baseURL: URL(string: "http://127.0.0.1:8080")!, tokenStore: InMemoryTokenStore(token: "abc"))
        XCTAssertEqual(http.wsURL()?.absoluteString, "ws://127.0.0.1:8080/ws?token=abc")
        XCTAssertEqual(http.artifactURL(id: "art_1")?.absoluteString, "http://127.0.0.1:8080/artifacts/art_1?token=abc")

        let https = ZenForgeClient(baseURL: URL(string: "https://zf.example")!, tokenStore: InMemoryTokenStore(token: "abc"))
        XCTAssertEqual(https.wsURL()?.absoluteString, "wss://zf.example/ws?token=abc")

        let unpaired = ZenForgeClient(baseURL: URL(string: "http://localhost:9000/")!, tokenStore: InMemoryTokenStore())
        XCTAssertEqual(unpaired.wsURL()?.absoluteString, "ws://localhost:9000/ws")
        XCTAssertEqual(unpaired.artifactURL(id: "art_1")?.absoluteString, "http://localhost:9000/artifacts/art_1")
        XCTAssertFalse(unpaired.isPaired)
    }

    @MainActor
    func testSkillCatalogAndMcpPresetDecoding() throws {
        let catalogJSON = #"{"id":"code-reviewer","name":"Code Reviewer","category":"Coding","description":"Review code","content":"body","featured":true}"#
        let item = try JSONDecoder().decode(SkillCatalogItem.self, from: Data(catalogJSON.utf8))
        XCTAssertEqual(item.id, "code-reviewer")
        XCTAssertEqual(item.name, "Code Reviewer")
        XCTAssertEqual(item.category, "Coding")
        XCTAssertEqual(item.content, "body")
        XCTAssertTrue(item.featured)

        let presetJSON = #"{"name":"GitHub","command":"npx","args":["-y","@modelcontextprotocol/server-github"],"category":"Coding","description":"Issues and PRs","featured":true}"#
        let preset = try JSONDecoder().decode(McpPreset.self, from: Data(presetJSON.utf8))
        XCTAssertEqual(preset.name, "GitHub")
        XCTAssertEqual(preset.category, "Coding")
        XCTAssertEqual(preset.descriptionText, "Issues and PRs")
        XCTAssertTrue(preset.featured)
        XCTAssertEqual(McpPreset.builtIns.count, 12)
    }
}
