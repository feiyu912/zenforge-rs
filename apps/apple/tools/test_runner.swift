import Foundation

// Fallback runner for toolchains without XCTest (e.g. Command Line Tools only).
// Compile it together with the library sources (see `swift test` fallback in the README note):
// swiftc -swift-version 6 -parse-as-library Sources/ZenForgeKit/*.swift tools/test_runner.swift -o /tmp/zf-tests
@main
struct ZenForgeKitRunner {
    struct Failure: Error, CustomStringConvertible {
        let message: String
        var description: String { message }
    }

    static func checkTrue(_ condition: Bool, _ message: @autoclosure () -> String = "", line: Int = #line) throws {
        guard condition else {
            throw Failure(message: message().isEmpty ? "expectation failed at line \(line)" : "\(message()) (line \(line))")
        }
    }

    static func main() async {
        var tests: [(name: String, body: () async throws -> Void)] = []
        func register(_ name: String, _ body: @escaping () async throws -> Void) {
            let entry: (name: String, body: () async throws -> Void) = (name, body)
            tests.append(entry)
        }

        register("decodesReadyFrame") {
            let frame = try WsServerFrame(jsonString: #"{"op":"ready","protocol":"zenforge-ws-mux/1","streams":["run","approvals","jobs"]}"#)
            try checkTrue(frame == .ready(protocolVersion: "zenforge-ws-mux/1", streams: ["run", "approvals", "jobs"]))
        }

        register("decodesEventFrameWithFlatRecord") {
            let frame = try WsServerFrame(jsonString: #"{"op":"event","id":"sub-run-abc","stream":"run","run_id":"abc","data":{"seq":3,"ts":"2026-12-15T10:00:00Z","type":"model_delta","content":"hello"}}"#)
            guard case .event(let id, let stream, let runId, let record) = frame else {
                try checkTrue(false, "expected .event")
                return
            }
            try checkTrue(id == "sub-run-abc")
            try checkTrue(stream == "run")
            try checkTrue(runId == "abc")
            try checkTrue(record.seq == 3)
            try checkTrue(record.ts == "2026-12-15T10:00:00Z")
            try checkTrue(record.type == "model_delta")
            try checkTrue(record.delta == "hello")
            try checkTrue(!record.isTerminal)
        }

        register("decodesSnapshotFrameForApprovals") {
            let frame = try WsServerFrame(jsonString: #"{"op":"snapshot","id":"sub-approvals","stream":"approvals","data":[{"id":"ap-1","run_id":"r-1","kind":{"type":"shell_command","command":"ls"},"reason":"needs shell","created_at":"2026-12-15T10:00:00Z"}]}"#)
            guard case .snapshot(let id, let stream, let data) = frame else {
                try checkTrue(false, "expected .snapshot")
                return
            }
            try checkTrue(id == "sub-approvals")
            try checkTrue(stream == "approvals")
            let approvals = try data.decodeJSON([ApprovalRequest].self)
            try checkTrue(approvals.count == 1)
            try checkTrue(approvals[0].id == "ap-1")
            try checkTrue(approvals[0].runId == "r-1")
            try checkTrue(approvals[0].kindType == "shell_command")
            try checkTrue(approvals[0].kind["command"]?.stringValue == "ls")
        }

        register("decodesEOFAndAckAndErrorFrames") {
            try checkTrue(try WsServerFrame(jsonString: #"{"op":"eof","id":"sub-run-abc","stream":"run"}"#) == .eof(id: "sub-run-abc", stream: "run"))
            try checkTrue(try WsServerFrame(jsonString: #"{"op":"ack","action":"resolve_approval","ok":true,"approval_id":"ap-1","error":null}"#) == .ack(action: "resolve_approval", ok: true, error: nil))
            try checkTrue(try WsServerFrame(jsonString: #"{"op":"error","id":"sub-x","message":"unknown stream"}"#) == .error(id: "sub-x", message: "unknown stream"))
            let terminal = try WsServerFrame(jsonString: #"{"op":"event","id":"sub-run-abc","stream":"run","run_id":"abc","data":{"seq":9,"ts":"2026-12-15T10:00:09Z","type":"run_completed","content":"done"}}"#)
            guard case .event(_, _, _, let record) = terminal else { return try checkTrue(false, "expected terminal event") }
            try checkTrue(record.isTerminal && record.content == "done")
        }

        register("decodesPairingStartWithOptionalLanIp") {
            let withLan = try JSONDecoder().decode(PairingStartResponse.self, from: Data(#"{"code":"123456","expires_at":"2026-12-15T10:05:00Z","pair_path":"/#pair=123456","lan_ip":"192.168.1.10"}"#.utf8))
            try checkTrue(withLan.code == "123456")
            try checkTrue(withLan.pairPath == "/#pair=123456")
            try checkTrue(withLan.lanIp == "192.168.1.10")
            let legacy = try JSONDecoder().decode(PairingStartResponse.self, from: Data(#"{"code":"654321","expires_at":"2026-12-15T10:05:00Z","pair_path":"/#pair=654321"}"#.utf8))
            try checkTrue(legacy.code == "654321")
            try checkTrue(legacy.lanIp == nil)
        }

        register("parsePairingQRPayload") {
            // http(s)://<host>[:port]/#pair=<code>
            let http = parsePairingQRPayload("http://192.168.1.10:8787/#pair=123456")
            try checkTrue(http?.serverURL == "http://192.168.1.10:8787")
            try checkTrue(http?.code == "123456")
            let https = parsePairingQRPayload("https://zf.example/#pair=654321")
            try checkTrue(https?.serverURL == "https://zf.example")
            try checkTrue(https?.code == "654321")
            let withPath = parsePairingQRPayload("http://192.168.1.10:8787/app/#pair=111111")
            try checkTrue(withPath?.serverURL == "http://192.168.1.10:8787/app")
            try checkTrue(withPath?.code == "111111")
            let padded = parsePairingQRPayload("  http://10.0.0.5:8787/#pair=000042\n")
            try checkTrue(padded?.serverURL == "http://10.0.0.5:8787")
            try checkTrue(padded?.code == "000042")

            // zenforge://pair?url=<encoded_url>&code=<code>
            let custom = parsePairingQRPayload("zenforge://pair?url=http%3A%2F%2F192.168.1.10%3A8787&code=246810")
            try checkTrue(custom?.serverURL == "http://192.168.1.10:8787")
            try checkTrue(custom?.code == "246810")
            let customWithPath = parsePairingQRPayload("zenforge://pair?url=https%3A%2F%2Fzf.example%2Fapp&code=135790")
            try checkTrue(customWithPath?.serverURL == "https://zf.example/app")
            try checkTrue(customWithPath?.code == "135790")

            // Invalid payloads
            try checkTrue(parsePairingQRPayload("") == nil)
            try checkTrue(parsePairingQRPayload("hello world") == nil)
            try checkTrue(parsePairingQRPayload("http://192.168.1.10:8787/") == nil)
            try checkTrue(parsePairingQRPayload("http://192.168.1.10:8787/#pair=12345") == nil)
            try checkTrue(parsePairingQRPayload("http://192.168.1.10:8787/#pair=1234567") == nil)
            try checkTrue(parsePairingQRPayload("http://192.168.1.10:8787/#pair=abcdef") == nil)
            try checkTrue(parsePairingQRPayload("ftp://192.168.1.10:8787/#pair=123456") == nil)
            try checkTrue(parsePairingQRPayload("#pair=123456") == nil)
            try checkTrue(parsePairingQRPayload("zenforge://pair?url=http%3A%2F%2F192.168.1.10%3A8787&code=abc") == nil)
            try checkTrue(parsePairingQRPayload("zenforge://pair?url=&code=123456") == nil)
            try checkTrue(parsePairingQRPayload("zenforge://pair?code=123456") == nil)
            try checkTrue(parsePairingQRPayload("zenforge://other?url=http%3A%2F%2Fh&code=123456") == nil)
        }

        register("decodesBotDefinitionAndPairing") {
            let bot = try JSONDecoder().decode(BotDefinition.self, from: Data(#"{"id":"bot_1","name":"Watcher","description":"d","instructions":"i","created_at":"2026-12-15T10:00:00Z","updated_at":"2026-12-15T10:00:01Z"}"#.utf8))
            try checkTrue(bot.memoryNamespace == "bot_1")
            try checkTrue(bot.timezone == "UTC")
            try checkTrue(bot.enabled && !bot.allowOverlap)
            let pairing = try JSONDecoder().decode(PairingCompleteResponse.self, from: Data(#"{"device":{"id":"dev_1","name":"My Mac","created_at":"2026-12-15T10:00:00Z"},"token":"secret-token"}"#.utf8))
            try checkTrue(pairing.device.id == "dev_1" && pairing.token == "secret-token")
        }

        register("decodesRunHistoryAndConfigViews") {
            let summary = try JSONDecoder().decode(RunSummary.self, from: Data(#"{"run_id":"r1","title":"Hi","status":"running","seq":4,"turn_count":2,"workspace":"/tmp","workspace_name":"tmp"}"#.utf8))
            try checkTrue(summary.runId == "r1" && summary.turnCount == 2)
            let history = try JSONDecoder().decode(RunHistory.self, from: Data(#"{"run_id":"r1","title":"Hi","status":"completed","last_seq":4,"turn_count":2,"workspace":null,"workspace_name":null,"messages":[{"role":"user","content":"hey"},{"role":"assistant","content":"yo"}]}"#.utf8))
            try checkTrue(history.messages.map(\.role) == ["user", "assistant"] && history.workspace == nil)
            let model = try JSONDecoder().decode(ModelConfigView.self, from: Data(#"{"provider":"openai","base_url":"https://api.example","model":"gpt","api_key_set":true,"active_profile":"default","reasoning_effort":"medium"}"#.utf8))
            try checkTrue(model.baseUrl == "https://api.example" && model.apiKeySet)
            let web = try JSONDecoder().decode(WebConfigView.self, from: Data(#"{"searxng_url":"https://searx.example","jina_fallback":false,"rrf_merge":true,"exa_api_key_set":false,"tavily_api_key_set":false,"brave_api_key_set":false}"#.utf8))
            try checkTrue(web.searxngUrl == "https://searx.example" && web.rrfMerge)
        }

        register("parseArtifactImages") {
            let text = "Took a screenshot: [artifact:image id=art_1 url=/artifacts/art_1 mime=image/png bytes=24][artifact:image id=art_2 url=/artifacts/art_2 mime=image/jpeg bytes=10] source=shot://desktop/1"
            let refs = parseArtifactImages(from: text)
            try checkTrue(refs == [
                ArtifactImageRef(id: "art_1", url: "/artifacts/art_1", mime: "image/png", bytes: 24),
                ArtifactImageRef(id: "art_2", url: "/artifacts/art_2", mime: "image/jpeg", bytes: 10),
            ])
            try checkTrue("[artifact:file id=art_9] and [artifact:image id=art_7]".parseArtifactImages() == [ArtifactImageRef(id: "art_7", url: "/artifacts/art_7", mime: "image/*", bytes: 0)])
        }

        register("decodesTeamRunRecord") {
            let json = #"""
            {"team_id":"team","created_at":"2026-12-15T10:00:00Z","status":"completed","total_tokens":1234,
             "results":[{"task_id":"research","role":"researcher","status":"succeeded","summary":"found sources","error":null,"tokens_used":500,"duration_ms":1200}],
             "board_messages":[{"id":1,"team_id":"team","from":"researcher","to":null,"kind":"result","body":"done","created_at":"2026-12-15T10:00:05Z"}]}
            """#
            let record = try JSONDecoder().decode(TeamRunRecord.self, from: Data(json.utf8))
            try checkTrue(record.teamId == "team")
            try checkTrue(record.status == "completed")
            try checkTrue(record.totalTokens == 1234)
            try checkTrue(record.results.count == 1)
            try checkTrue(record.results[0].taskId == "research")
            try checkTrue(record.results[0].status == "succeeded")
            try checkTrue(record.results[0].tokensUsed == 500)
            try checkTrue(record.results[0].durationMs == 1200)
            try checkTrue(record.results[0].error == nil)
            try checkTrue(record.boardMessages.count == 1)
            try checkTrue(record.boardMessages[0].id == "1")
            try checkTrue(record.boardMessages[0].from == "researcher")
            try checkTrue(record.boardMessages[0].to == nil)
            try checkTrue(record.boardMessages[0].kind == "result")
            try checkTrue(record.error == nil)
        }

        register("decodesComputerStatus") {
            let json = #"{"enabled":true,"killed":false,"browser_enabled":true,"platform":"macos"}"#
            let status = try JSONDecoder().decode(ComputerStatus.self, from: Data(json.utf8))
            try checkTrue(status.enabled)
            try checkTrue(!status.killed)
            try checkTrue(status.browserEnabled)
            try checkTrue(status.platform == "macos")
        }

        register("inMemoryTokenStoreRoundtrip") {
            let store = InMemoryTokenStore()
            try checkTrue(store.loadToken() == nil)
            try store.saveToken("tok-1")
            try checkTrue(store.loadToken() == "tok-1")
            try store.saveToken("tok-2")
            try checkTrue(store.loadToken() == "tok-2")
            try store.deleteToken()
            try checkTrue(store.loadToken() == nil)
        }

        register("wsURLAndArtifactURL") {
            let checks: [Bool] = await MainActor.run {
                let http = ZenForgeClient(baseURL: URL(string: "http://127.0.0.1:8080")!, tokenStore: InMemoryTokenStore(token: "abc"))
                let https = ZenForgeClient(baseURL: URL(string: "https://zf.example")!, tokenStore: InMemoryTokenStore(token: "abc"))
                let unpaired = ZenForgeClient(baseURL: URL(string: "http://localhost:9000/")!, tokenStore: InMemoryTokenStore())
                return [
                    http.wsURL()?.absoluteString == "ws://127.0.0.1:8080/ws?token=abc",
                    http.artifactURL(id: "art_1")?.absoluteString == "http://127.0.0.1:8080/artifacts/art_1?token=abc",
                    https.wsURL()?.absoluteString == "wss://zf.example/ws?token=abc",
                    unpaired.wsURL()?.absoluteString == "ws://localhost:9000/ws",
                    unpaired.artifactURL(id: "art_1")?.absoluteString == "http://localhost:9000/artifacts/art_1",
                    !unpaired.isPaired,
                ]
            }
            try checkTrue(checks.allSatisfy { $0 }, "URL building failed: \(checks)")
        }

        var failures: [String] = []
        for entry in tests {
            do {
                try await entry.body()
                print("PASS \(entry.name)")
            } catch {
                failures.append(entry.name)
                print("FAIL \(entry.name): \(error)")
            }
        }
        if failures.isEmpty {
            print("All \(tests.count) tests passed")
        } else {
            print("\(failures.count) of \(tests.count) tests failed: \(failures.joined(separator: ", "))")
            exit(1)
        }
    }
}
