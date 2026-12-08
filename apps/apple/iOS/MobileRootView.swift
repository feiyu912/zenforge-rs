import SwiftUI
import UIKit
import ZenForgeKit
import ZenForgeKitUI

struct MobileRootView: View {
    let tokenStore: any TokenStore

    @State private var client: ZenForgeClient?
    @State private var isPairing = false

    var body: some View {
        Group {
            if let client {
                MobileTabs(client: client) {
                    client.disconnect()
                    self.client = nil
                    isPairing = true
                }
                .environment(\.zenforge, client)
                .task { await connect(client) }
            } else {
                PairingView(tokenStore: tokenStore, isPresented: $isPairing) { paired in
                    client = paired
                }
            }
        }
        .animation(.default, value: client?.baseURL)
        .onAppear {
            if client == nil, tokenStore.loadToken() != nil {
                client = ServerSettings.makeClient(ServerSettings.resolvedURLString(), tokenStore: tokenStore)
            }
        }
    }

    private func connect(_ client: ZenForgeClient) async {
        client.connect()
        _ = try? await client.listRuns()
        _ = try? await client.listApprovals()
        _ = try? await client.listBots()
        _ = try? await client.listTeams()
        _ = try? await client.listArtifacts()
        _ = try? await client.fetchComputerStatus()
    }
}

// MARK: - Tabs

private struct MobileTabs: View {
    let client: ZenForgeClient
    let onUnpair: () -> Void

    var body: some View {
        TabView {
            NavigationStack {
                MobileChatView(client: client)
            }
            .tabItem { Label("Chat", systemImage: "bubble.left.and.bubble.right") }

            NavigationStack {
                MobileApprovalsView(client: client)
            }
            .tabItem { Label("Approvals", systemImage: "checkmark.shield") }
            .badge(client.approvals.count)

            NavigationStack {
                MobileBotsView(client: client)
            }
            .tabItem { Label("Bots", systemImage: "cpu") }

            NavigationStack {
                TeamsView()
            }
            .tabItem { Label("Teams", systemImage: "person.3") }

            NavigationStack {
                ArtifactsView()
            }
            .tabItem { Label("Artifacts", systemImage: "photo.on.rectangle") }

            NavigationStack {
                MobileComputerView()
            }
            .tabItem { Label("Desktop", systemImage: "desktopcomputer") }

            NavigationStack {
                MobileSettingsView(client: client, onUnpair: onUnpair)
            }
            .tabItem { Label("Settings", systemImage: "gearshape") }
        }
    }
}

/// iOS Desktop & Browser tab: the shared control bar plus computer status.
private struct MobileComputerView: View {
    @Environment(\.zenforge) private var client

    var body: some View {
        VStack(spacing: 0) {
            ComputerControlBar()
            Divider()
            List {
                if let status = client?.computerStatus {
                    LabeledContent("Desktop computer-use", value: status.enabled ? "Enabled" : "Disabled")
                    LabeledContent("Kill switch", value: status.killed ? "Engaged" : "Released")
                    LabeledContent("Browser MCP", value: status.browserEnabled ? "Enabled" : "Disabled")
                    LabeledContent("Platform", value: status.platform.isEmpty ? "—" : status.platform)
                } else {
                    Text("Fetching computer-use status…").foregroundStyle(.secondary)
                }
            }
        }
        .navigationTitle("Desktop & Browser")
        .navigationBarTitleDisplayMode(.inline)
        .task { _ = try? await client?.fetchComputerStatus() }
    }
}

// MARK: - Pairing onboarding

struct PairingView: View {
    let tokenStore: any TokenStore
    @Binding var isPresented: Bool
    let onPaired: (ZenForgeClient) -> Void

    @State private var serverURL = ServerSettings.savedURL() ?? ""
    @State private var code = ""
    @State private var isBusy = false
    @State private var showScanner = false
    @State private var errorMessage: String?

    private var canSubmit: Bool {
        !serverURL.trimmingCharacters(in: .whitespaces).isEmpty && code.count >= 4 && !isBusy
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 22) {
                    VStack(alignment: .leading, spacing: 6) {
                        Image(systemName: "iphone.gen3.radiowaves.left.and.right")
                            .font(.system(size: 40))
                            .foregroundStyle(.tint)
                        Text("Pair with your Mac").font(.largeTitle.bold())
                        Text("Open ZenForge on your Mac → Settings & Pairing → Start Pairing, then scan the QR code or enter the code below.")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    }

                    Button {
                        errorMessage = nil
                        showScanner = true
                    } label: {
                        HStack {
                            if isBusy { ProgressView().tint(.white) }
                            Label("Scan QR Code", systemImage: "qrcode.viewfinder")
                                .font(.headline)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(isBusy)

                    Divider()

                    VStack(alignment: .leading, spacing: 8) {
                        Text("Server URL").font(.caption).foregroundStyle(.secondary)
                        TextField("http://192.168.1.10:8787", text: $serverURL)
                            .textContentType(.URL)
                            .keyboardType(.URL)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(12)
                            .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
                    }

                    VStack(alignment: .leading, spacing: 8) {
                        Text("6-digit code").font(.caption).foregroundStyle(.secondary)
                        TextField("000000", text: $code)
                            .keyboardType(.numberPad)
                            .font(.system(size: 34, weight: .semibold, design: .monospaced))
                            .tracking(8)
                            .multilineTextAlignment(.center)
                            .padding(12)
                            .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
                            .onChange(of: code) { _, newValue in
                                code = String(newValue.filter(\.isNumber).prefix(6))
                            }
                    }

                    if let errorMessage {
                        Label(errorMessage, systemImage: "exclamationmark.triangle")
                            .font(.callout)
                            .foregroundStyle(.red)
                    }

                    Button {
                        Task { await pair() }
                    } label: {
                        HStack {
                            if isBusy { ProgressView().tint(.white) }
                            Text(isBusy ? "Pairing…" : "Pair Device")
                                .font(.headline)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canSubmit)

                    Text("The code is single-use and expires in a couple of minutes.")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                }
                .padding(24)
            }
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if isPresented {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Cancel") { isPresented = false }
                    }
                }
            }
            .sheet(isPresented: $showScanner) {
                QRScannerView(
                    onScan: { scanned in
                        showScanner = false
                        Task { await pair(scannedQR: scanned) }
                    },
                    onCancel: { showScanner = false }
                )
                .ignoresSafeArea()
            }
        }
    }

    private func pair() async {
        errorMessage = nil
        let url = ServerSettings.normalized(serverURL)
        guard let candidate = ServerSettings.makeClient(url, tokenStore: tokenStore) else {
            errorMessage = "That server URL doesn't look right."
            return
        }
        isBusy = true
        defer { isBusy = false }
        do {
            ServerSettings.saveURL(url)
            _ = try await candidate.completePairing(
                code: code,
                deviceName: UIDevice.current.name
            )
            onPaired(candidate)
        } catch {
            errorMessage = "Pairing failed: \(error.localizedDescription)"
        }
    }

    /// Parses a scanned QR payload, fills in the form, and pairs automatically
    /// using the embedded server URL + code.
    private func pair(scannedQR raw: String) async {
        errorMessage = nil
        guard let payload = parsePairingQRPayload(raw) else {
            errorMessage = "That QR code isn't a ZenForge pairing code. Try scanning again or enter the code manually."
            return
        }
        let url = ServerSettings.normalized(payload.serverURL)
        serverURL = url
        code = payload.code
        guard let candidate = ServerSettings.makeClient(url, tokenStore: tokenStore) else {
            errorMessage = "The QR code contained an invalid server URL."
            return
        }
        isBusy = true
        defer { isBusy = false }
        do {
            ServerSettings.saveURL(url)
            _ = try await candidate.completePairing(
                code: payload.code,
                deviceName: UIDevice.current.name
            )
            onPaired(candidate)
        } catch {
            errorMessage = "Pairing failed: \(error.localizedDescription)"
        }
    }
}

// MARK: - Chat tab

struct MobileChatView: View {
    let client: ZenForgeClient

    @State private var draft = ""
    @State private var history: [HistoryMessage] = []
    @State private var live: ZenForgeClient.LiveRun?
    @State private var currentRunId: String?
    @State private var errorMessage: String?

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    if history.isEmpty && (live?.events.isEmpty ?? true) {
                        ContentUnavailableView(
                            "Start a Conversation",
                            systemImage: "bubble.left.and.bubble.right",
                            description: Text("Your prompt starts a run on the Mac server.")
                        )
                        .padding(.top, 40)
                    }

                    ForEach(Array(history.enumerated()), id: \.offset) { _, message in
                        MessageBubble(
                            role: message.role,
                            content: message.content,
                            images: message.role == "assistant" ? parseArtifactImages(from: message.content) : [],
                            artifactURL: { client.artifactURL(id: $0) }
                        )
                    }

                    if let live {
                        LiveObserver(live: live) { live in
                            VStack(alignment: .leading, spacing: 8) {
                                ForEach(activityItems(from: live.events)) { item in
                                    ActivityItemRow(item: item)
                                }
                            }
                        }
                    }

                    if client.wsConnected && isStreaming {
                        StreamingDots().padding(.leading, 12)
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .padding(16)
            }
            .onChange(of: scrollKey) { _, _ in
                withAnimation(.easeOut(duration: 0.15)) { proxy.scrollTo("bottom", anchor: .bottom) }
            }
        }
        .safeAreaInset(edge: .top) {
            VStack(spacing: 0) {
                statusBar
                ComputerControlBar()
            }
        }
        .safeAreaInset(edge: .bottom) { composer }
        .navigationTitle("Chat")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: currentRunId) { await refresh() }
        .onChange(of: live?.events.count) { _, _ in syncLive() }
    }

    private var isStreaming: Bool {
        guard let live else { return false }
        return !live.isEOF
    }

    private var scrollKey: String { "\(history.count)-\(live?.events.count ?? 0)" }

    private var statusBar: some View {
        HStack(spacing: 6) {
            StatusDot(connected: client.wsConnected)
            Text(client.wsConnected ? "Connected" : "Offline")
                .font(.caption)
            Spacer()
            if isStreaming, let runId = currentRunId {
                Button(role: .destructive) {
                    Task { try? await client.cancelRun(runId: runId) }
                } label: {
                    Label("Cancel", systemImage: "stop.circle")
                        .labelStyle(.titleAndIcon)
                        .font(.caption)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .background(.bar)
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 10) {
            TextField("Message…", text: $draft, axis: .vertical)
                .lineLimit(1...5)
                .padding(10)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))

            Button {
                Task { await send() }
            } label: {
                Image(systemName: "paperplane.fill")
                    .font(.title3)
                    .padding(10)
            }
            .buttonStyle(.borderedProminent)
            .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !client.wsConnected)
        }
        .padding(12)
        .background(.bar)
    }

    private func send() async {
        let prompt = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty else { return }
        draft = ""
        do {
            let response: CreateRunResponse
            if let runId = currentRunId {
                response = try await client.continueRun(runId: runId, prompt: prompt)
            } else {
                response = try await client.createRun(prompt: prompt)
            }
            currentRunId = response.runId
        } catch {
            errorMessage = error.localizedDescription
            draft = prompt
        }
    }

    private func refresh() async {
        guard let runId = currentRunId else {
            history = []
            live = nil
            return
        }
        do {
            let runHistory = try await client.openRun(runId)
            history = runHistory.messages
            live = client.liveRun(runId)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func syncLive() {
        guard let runId = currentRunId else { return }
        live = client.liveRun(runId)
    }
}

// MARK: - Approvals tab

struct MobileApprovalsView: View {
    let client: ZenForgeClient

    var body: some View {
        Group {
            if client.approvals.isEmpty {
                ContentUnavailableView(
                    "No Pending Approvals",
                    systemImage: "checkmark.shield",
                    description: Text("Runs that need your permission show up here.")
                )
            } else {
                List(client.approvals) { approval in
                    ApprovalBanner(approval: approval)
                        .listRowSeparator(.hidden)
                        .swipeActions {
                            Button("Approve") {
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .approved) }
                            }
                            .tint(.green)
                            Button("Deny", role: .destructive) {
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                            }
                        }
                }
                .refreshable { _ = try? await client.listApprovals() }
            }
        }
        .navigationTitle("Approvals")
        .task { _ = try? await client.listApprovals() }
    }
}

// MARK: - Bots tab

struct MobileBotsView: View {
    let client: ZenForgeClient
    @State private var showCreate = false

    var body: some View {
        Group {
            if client.bots.isEmpty {
                ContentUnavailableView {
                    Label("No Bots Yet", systemImage: "cpu")
                } description: {
                    Text("Create a bot from your Mac to run prompts on a schedule.")
                }
            } else {
                List(client.bots) { bot in
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(bot.name).font(.headline)
                                if !bot.description.isEmpty {
                                    Text(bot.description).font(.caption).foregroundStyle(.secondary)
                                }
                            }
                            Spacer()
                            Toggle("", isOn: Binding(
                                get: { bot.enabled },
                                set: { enabled in Task { _ = try? await client.toggleBot(id: bot.id, enabled: enabled) } }
                            ))
                            .labelsHidden()
                        }
                        HStack {
                            Button {
                                Task { _ = try? await client.triggerBot(id: bot.id) }
                            } label: {
                                Label("Run Now", systemImage: "play.fill")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            Spacer()
                            if let spec = bot.scheduleSpec, !spec.isEmpty {
                                Text(spec).font(.caption2.monospaced()).foregroundStyle(.tertiary)
                            }
                        }
                    }
                    .padding(.vertical, 4)
                }
                .refreshable { _ = try? await client.listBots() }
            }
        }
        .navigationTitle("Bots")
        .task { _ = try? await client.listBots() }
    }
}

// MARK: - Settings tab

struct MobileSettingsView: View {
    let client: ZenForgeClient
    let onUnpair: () -> Void

    @State private var devices: [DeviceRecord] = []
    @State private var probe: WebProbeResult?
    @State private var errorMessage: String?

    var body: some View {
        List {
            Section("Server") {
                LabeledContent("URL", value: client.baseURL.absoluteString)
                LabeledContent("Connection") {
                    HStack(spacing: 6) {
                        StatusDot(connected: client.wsConnected)
                        Text(client.wsConnected ? "Connected" : "Offline")
                    }
                }
            }

            Section("Paired Devices") {
                if devices.isEmpty {
                    Text("No devices").foregroundStyle(.secondary)
                } else {
                    ForEach(devices) { device in
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(device.name.isEmpty ? "Unnamed" : device.name)
                                Text(device.createdAt).font(.caption2).foregroundStyle(.tertiary)
                            }
                            Spacer()
                            Button("Revoke", role: .destructive) {
                                Task { await revoke(device) }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                    }
                }
            }

            Section("Web Search") {
                Button {
                    Task { probe = try? await client.testWebSearch() }
                } label: {
                    Label("Test Web Search", systemImage: "magnifyingglass")
                }
                if let probe {
                    LabeledContent("Result", value: probe.ok ? "\(probe.hits) hits · \(probe.provider)" : (probe.error ?? "Failed"))
                }
            }

            if let errorMessage {
                Section {
                    Text(errorMessage).font(.caption).foregroundStyle(.red)
                }
            }

            Section {
                Button("Unpair This iPhone", role: .destructive) {
                    try? client.signOut()
                    onUnpair()
                }
            }
        }
        .navigationTitle("Settings")
        .task { await refreshDevices() }
    }

    private func refreshDevices() async {
        do { devices = try await client.listDevices() } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func revoke(_ device: DeviceRecord) async {
        do {
            try await client.revokeDevice(id: device.id)
            devices = try await client.listDevices()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
