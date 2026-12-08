import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacRootView: View {
    let client: ZenForgeClient

    @State private var selection: Destination?
    @State private var showSettings = false
    @State private var showCreateBot = false
    @State private var chatModel: ChatModel

    enum Destination: Hashable {
        case newChat
        case run(String)
        case bots
        case approvals
        case teams
        case artifacts
        case computer
    }

    init(client: ZenForgeClient) {
        self.client = client
        _chatModel = State(initialValue: ChatModel(client: client))
    }

    private var destinations: [Destination] {
        [.newChat, .bots, .approvals] + client.runs.map { .run($0.runId) }
    }

    var body: some View {
        NavigationSplitView {
            sidebar
        } detail: {
            detail
        }
        .environment(\.zenforge, client)
        .environment(chatModel)
        .background(Color(nsColor: .windowBackgroundColor))
        .sheet(isPresented: $showSettings) {
            MacSettingsView(client: client)
                .environment(\.zenforge, client)
        }
        .sheet(isPresented: $showCreateBot) {
            CreateBotSheet()
                .environment(\.zenforge, client)
        }
        .onAppear {
            selection = selection ?? client.runs.first.map { .run($0.runId) } ?? .newChat
        }
        .onChange(of: destinations) { _, newValue in
            if let selection, !newValue.contains(selection), case .run = selection {
                self.selection = .newChat
            }
            if self.selection == nil { self.selection = newValue.first }
        }
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        List(selection: $selection) {
            Section {
                Label("New Conversation", systemImage: "square.and.pencil")
                    .tag(Destination.newChat as Destination?)
            }

            workspaceSections

            Section("Workspace") {
                Label("Bots", systemImage: "cpu")
                    .tag(Destination.bots as Destination?)
                Label("Teams", systemImage: "person.3")
                    .tag(Destination.teams as Destination?)
                Label("Artifacts", systemImage: "photo.on.rectangle")
                    .tag(Destination.artifacts as Destination?)
                Label("Desktop & Browser", systemImage: "desktopcomputer")
                    .tag(Destination.computer as Destination?)
                approvalsRow
            }

            Section {
                Button {
                    showSettings = true
                } label: {
                    Label("Settings & Pairing", systemImage: "gearshape")
                }
                .buttonStyle(.plain)
            }
        }
        .navigationSplitViewColumnWidth(min: 220, ideal: 260, max: 320)
        .listStyle(.sidebar)
        .safeAreaInset(edge: .bottom) {
            connectionFooter
        }
    }

    @ViewBuilder
    private var workspaceSections: some View {
        let groups = Dictionary(grouping: client.runs) { $0.workspaceName ?? "No workspace" }
        ForEach(groups.keys.sorted(), id: \.self) { name in
            Section(name) {
                ForEach(groups[name] ?? []) { run in
                    RunRow(run: run)
                        .tag(Destination.run(run.runId) as Destination?)
                }
            }
        }
    }

    private var approvalsRow: some View {
        HStack {
            Label("Approvals", systemImage: "checkmark.shield")
            Spacer()
            if !client.approvals.isEmpty {
                Text("\(client.approvals.count)")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 1)
                    .background(.red, in: Capsule())
            }
        }
        .tag(Destination.approvals as Destination?)
    }

    private var connectionFooter: some View {
        HStack(spacing: 6) {
            StatusDot(connected: client.wsConnected)
            Text(client.wsConnected ? "Connected" : "Offline")
            Spacer()
            Text(client.baseURL.host ?? "")
                .lineLimit(1)
                .truncationMode(.middle)
        }
        .font(.caption2)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
    }

    // MARK: - Detail

    @ViewBuilder
    private var detail: some View {
        switch selection ?? .newChat {
        case .run(let runId):
            MacChatView(client: client, runId: runId, chatModel: chatModel)
        case .newChat:
            MacChatView(client: client, runId: nil, chatModel: chatModel)
        case .bots:
            MacBotsView(client: client, showCreateBot: $showCreateBot)
        case .approvals:
            MacApprovalsView(client: client)
        case .teams:
            TeamsView()
        case .artifacts:
            ArtifactsView()
        case .computer:
            ComputerControlView()
        }
    }
}

private struct RunRow: View {
    let run: RunSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(run.title)
                .font(.callout)
                .lineLimit(1)
            HStack(spacing: 6) {
                Text(run.status)
                    .font(.caption2.weight(.medium))
                    .foregroundStyle(statusColor)
                Text("· \(run.turnCount) turns")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.vertical, 2)
    }

    private var statusColor: Color {
        switch run.status {
        case "running": return .blue
        case "completed": return .green
        case "failed": return .red
        case "cancelled": return .orange
        default: return .secondary
        }
    }
}

private struct MacApprovalsView: View {
    let client: ZenForgeClient

    var body: some View {
        Group {
            if client.approvals.isEmpty {
                ContentUnavailableView(
                    "No Pending Approvals",
                    systemImage: "checkmark.shield",
                    description: Text("Runs that need your permission will show up here.")
                )
            } else {
                List(client.approvals) { approval in
                    VStack(alignment: .leading, spacing: 10) {
                        ApprovalBanner(approval: approval)
                        HStack {
                            Spacer()
                            Button("Deny", role: .destructive) {
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                            }
                            Button("Approve") {
                                Task { try? await client.resolveApproval(id: approval.id, decision: .approved) }
                            }
                            .keyboardShortcut(.defaultAction)
                        }
                    }
                    .padding(.vertical, 6)
                }
            }
        }
        .navigationTitle("Approvals")
    }
}

/// Per-window chat state shared between the sidebar and the thread pane.
@MainActor
@Observable
final class ChatModel {
    var draft: String = ""
    private var client: ZenForgeClient?

    init(client: ZenForgeClient) {
        self.client = client
    }

    func send(runId: String?) async {
        guard let client else { return }
        let prompt = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty else { return }
        draft = ""
        do {
            if let runId {
                _ = try await client.continueRun(runId: runId, prompt: prompt)
            } else {
                _ = try await client.createRun(prompt: prompt)
                _ = try? await client.listRuns()
            }
        } catch {
            draft = prompt
        }
    }
}
