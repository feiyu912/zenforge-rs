import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacRootView: View {
    let client: ZenForgeClient

    @State private var selection: Destination?
    @State private var showSettings = false
    @State private var showCreateBot = false
    @State private var showInspector = true
    @State private var inspectorTab: InspectorTab = .approvals
    @State private var chatModel: ChatModel

    enum Destination: Hashable {
        case newChat
        case run(String)
        case bots
    }

    enum InspectorTab: String, CaseIterable, Hashable, Identifiable {
        case approvals
        case teams
        case artifacts
        case desktop

        var id: String { rawValue }

        var title: String {
            switch self {
            case .approvals: return "Approvals"
            case .teams: return "Teams"
            case .artifacts: return "Artifacts"
            case .desktop: return "Desktop"
            }
        }

        var systemImage: String {
            switch self {
            case .approvals: return "checkmark.shield"
            case .teams: return "person.3"
            case .artifacts: return "photo.on.rectangle"
            case .desktop: return "desktopcomputer"
            }
        }
    }

    init(client: ZenForgeClient) {
        self.client = client
        _chatModel = State(initialValue: ChatModel(client: client))
    }

    private var destinations: [Destination] {
        [.newChat, .bots] + client.runs.map { .run($0.runId) }
    }

    var body: some View {
        NavigationSplitView {
            sidebar
        } detail: {
            detail
        }
        .inspector(isPresented: $showInspector) {
            inspector
                .inspectorColumnWidth(min: 280, ideal: 340, max: 460)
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
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                inspectorButton
            }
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

    // MARK: - Inspector toggle

    private var inspectorButton: some View {
        Button {
            withAnimation(.easeInOut(duration: 0.15)) {
                showInspector.toggle()
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: "sidebar.right")
                if !client.approvals.isEmpty {
                    Text("\(client.approvals.count)")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(Color.secondary, in: Capsule())
                }
            }
        }
        .help(showInspector ? "Hide Inspector" : "Show Inspector")
        .accessibilityLabel("Inspector")
        .accessibilityValue(showInspector ? "Shown" : "Hidden")
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        List(selection: $selection) {
            Section {
                Label("New Conversation", systemImage: "square.and.pencil")
                    .tag(Destination.newChat as Destination?)
            }

            Section {
                workspaceSwitcher
            }

            Section {
                Label("Bots", systemImage: "cpu")
                    .tag(Destination.bots as Destination?)
            }

            workspaceSections

            Section {
                Button {
                    showSettings = true
                } label: {
                    Label("Settings", systemImage: "gearshape")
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

    private var workspaceSwitcher: some View {
        Menu {
            ForEach(client.knownWorkspaces, id: \.self) { path in
                Button {
                    Task { await switchWorkspace(to: path) }
                } label: {
                    if path == client.currentWorkspace {
                        Label(ZenForgeClient.workspaceName(of: path), systemImage: "checkmark")
                    } else {
                        Text(ZenForgeClient.workspaceName(of: path))
                    }
                }
            }
            if !client.knownWorkspaces.isEmpty {
                Divider()
            }
            Button {
                chooseWorkspaceFolder()
            } label: {
                Label("Choose Folder…", systemImage: "folder")
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "folder")
                    .foregroundStyle(.secondary)
                Text(currentWorkspaceLabel)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 0)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }
        }
        .menuStyle(.borderlessButton)
        .help(client.currentWorkspace.isEmpty ? "Workspace" : client.currentWorkspace)
    }

    private var currentWorkspaceLabel: String {
        client.currentWorkspace.isEmpty
            ? "Workspace"
            : ZenForgeClient.workspaceName(of: client.currentWorkspace)
    }

    private func chooseWorkspaceFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        panel.prompt = "Choose"
        panel.message = "Select a workspace folder"
        guard panel.runModal() == .OK, let url = panel.url, url.isFileURL else { return }
        Task { await switchWorkspace(to: url.path) }
    }

    private func switchWorkspace(to path: String) async {
        _ = try? await client.setWorkspace(path)
        _ = try? await client.listRuns()
    }

    @ViewBuilder
    private var workspaceSections: some View {
        let groups = Dictionary(grouping: client.runs) { run in
            run.workspace.flatMap { $0.isEmpty ? nil : $0 } ?? "No Workspace"
        }
        ForEach(groups.keys.sorted(), id: \.self) { key in
            Section(ZenForgeClient.workspaceName(of: key)) {
                ForEach(groups[key] ?? []) { run in
                    RunRow(run: run)
                        .tag(Destination.run(run.runId) as Destination?)
                }
            }
        }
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
        }
    }

    // MARK: - Right Inspector

    private var inspector: some View {
        VStack(spacing: 0) {
            Picker("Inspector", selection: $inspectorTab) {
                ForEach(InspectorTab.allCases) { tab in
                    Label(tab.title, systemImage: tab.systemImage)
                        .tag(tab)
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .padding(.horizontal, 12)
            .padding(.vertical, 10)

            Divider()

            Group {
                switch inspectorTab {
                case .approvals:
                    MacApprovalsView(client: client)
                case .teams:
                    TeamsView()
                case .artifacts:
                    ArtifactsView()
                case .desktop:
                    ComputerControlView()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(Color(nsColor: .windowBackgroundColor))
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
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .approved) }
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
