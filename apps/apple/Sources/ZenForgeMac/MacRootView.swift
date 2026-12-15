import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacRootView: View {
    let client: ZenForgeClient

    @State private var selection: Destination?
    @State private var showSettings = false
    @State private var showCreateBot = false
    @State private var showSidebar = true
    @State private var showInspector = true
    @State private var showSearch = false
    @State private var searchText = ""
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
        HStack(spacing: 0) {
            if showSidebar {
                sidebar
                    .frame(width: 248)
                    .transition(.move(edge: .leading))
            }
            mainStage
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            if showInspector {
                inspector
                    .frame(width: 340)
                    .transition(.move(edge: .trailing).combined(with: .opacity))
            }
        }
        .animation(.spring(response: 0.32, dampingFraction: 0.86), value: showSidebar)
        .animation(.spring(response: 0.32, dampingFraction: 0.86), value: showInspector)
        .background(Theme.canvas)
        .environment(\.zenforge, client)
        .environment(chatModel)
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
        .onReceive(NotificationCenter.default.publisher(for: .zenforgeOpenBots)) { _ in
            selection = .bots
        }
        .onReceive(NotificationCenter.default.publisher(for: .zenforgeOpenInspector)) { note in
            showInspector = true
            switch note.object as? String {
            case "teams": inspectorTab = .teams
            case "artifacts": inspectorTab = .artifacts
            case "desktop": inspectorTab = .desktop
            default: inspectorTab = .approvals
            }
        }
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(spacing: 0) {
            sidebarHeader
            sidebarBody
            sidebarFooter
        }
        .background(Theme.sidebar)
        .overlay(alignment: .trailing) {
            Rectangle().fill(Theme.border).frame(width: 1)
        }
    }

    private var sidebarHeader: some View {
        VStack(spacing: 10) {
            HStack(spacing: 4) {
                Button {
                    showSidebar.toggle()
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textSecondary)
                        .frame(width: 26, height: 26)
                }
                .buttonStyle(.plain)
                .help("Toggle Sidebar")

                Button {
                    withAnimation(.easeOut(duration: 0.15)) { showSearch.toggle() }
                } label: {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(showSearch ? Theme.textPrimary : Theme.textSecondary)
                        .frame(width: 26, height: 26)
                }
                .buttonStyle(.plain)
                .help("Search Conversations")

                Spacer(minLength: 0)
            }

            if showSearch {
                TextField("Search…", text: $searchText)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.textPrimary)
                    .padding(.horizontal, 10)
                    .frame(height: 30)
                    .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
                    .hairline(Theme.border, radius: 8)
            }

            Button {
                selection = .newChat
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "plus")
                        .font(.system(size: 12, weight: .medium))
                    Text("New Conversation")
                        .font(.system(size: 13, weight: .medium))
                    Spacer(minLength: 0)
                }
                .foregroundStyle(Theme.textPrimary)
                .padding(.horizontal, 10)
                .frame(height: 34)
                .frame(maxWidth: .infinity)
                .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
                .hairline(Theme.border, radius: 8)
            }
            .buttonStyle(.plain)
        }
        .padding(.top, 38)
        .padding(.horizontal, 12)
        .padding(.bottom, 10)
    }

    private var sidebarBody: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 2) {
                navRow(title: "Automations", systemImage: "clock", selected: selection == .bots) {
                    selection = .bots
                }
                workspaceMenuRow
            }
            .padding(.horizontal, 8)

            Rectangle()
                .fill(Theme.borderSubtle)
                .frame(height: 1)
                .padding(.horizontal, 12)
                .padding(.vertical, 10)

            conversationsList
        }
    }

    private func navRow(title: String, systemImage: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: systemImage)
                    .font(.system(size: 12.5))
                    .frame(width: 16)
                Text(title)
                    .font(.system(size: 13))
                Spacer(minLength: 0)
            }
            .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
            .padding(.horizontal, 8)
            .frame(height: 30)
            .frame(maxWidth: .infinity)
            .background(selected ? Theme.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
    }

    private var workspaceMenuRow: some View {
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
            if !client.knownWorkspaces.isEmpty { Divider() }
            Button {
                chooseWorkspaceFolder()
            } label: {
                Label("Choose Folder…", systemImage: "folder")
            }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: "folder")
                    .font(.system(size: 12.5))
                    .frame(width: 16)
                Text("Workspaces")
                    .font(.system(size: 13))
                Spacer(minLength: 0)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 9))
                    .foregroundStyle(Theme.textMuted)
            }
            .foregroundStyle(Theme.textSecondary)
            .padding(.horizontal, 8)
            .frame(height: 30)
            .frame(maxWidth: .infinity)
            .contentShape(Rectangle())
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize(horizontal: false, vertical: true)
        .help(client.currentWorkspace.isEmpty ? "Workspace" : client.currentWorkspace)
    }

    private var conversationsList: some View {
        let query = searchText.trimmingCharacters(in: .whitespaces).lowercased()
        let filtered = query.isEmpty ? client.runs : client.runs.filter { $0.title.lowercased().contains(query) }
        let groups = Dictionary(grouping: filtered) { run in
            run.workspace.flatMap { $0.isEmpty ? nil : $0 } ?? "No Workspace"
        }
        return LazyVStack(alignment: .leading, spacing: 2) {
            ForEach(groups.keys.sorted(), id: \.self) { key in
                Text(ZenForgeClient.workspaceName(of: key))
                    .font(.system(size: 11, weight: .semibold))
                    .textCase(.uppercase)
                    .foregroundStyle(Theme.textMuted)
                    .padding(.horizontal, 10)
                    .padding(.top, 10)
                    .padding(.bottom, 4)
                ForEach(groups[key] ?? []) { run in
                    ConversationRow(
                        run: run,
                        selected: selection == .run(run.runId),
                        running: isRunning(run)
                    ) {
                        selection = .run(run.runId)
                    }
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.bottom, 12)
    }

    private func isRunning(_ run: RunSummary) -> Bool {
        run.status == "running" || client.isStreaming(run.runId)
    }

    private var sidebarFooter: some View {
        VStack(spacing: 0) {
            Rectangle().fill(Theme.border).frame(height: 1)
            Button {
                showSettings = true
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 12.5))
                        .frame(width: 16)
                    Text("Settings")
                        .font(.system(size: 13))
                    Spacer(minLength: 0)
                }
                .foregroundStyle(Theme.textSecondary)
                .padding(.horizontal, 16)
                .frame(height: 42)
                .frame(maxWidth: .infinity)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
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

    // MARK: - Main stage

    private var mainStage: some View {
        VStack(spacing: 0) {
            topHeader
            detail
        }
        .background(Theme.canvas)
    }

    private var topHeader: some View {
        HStack(spacing: 10) {
            if !showSidebar {
                Button {
                    showSidebar = true
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textSecondary)
                        .frame(width: 26, height: 26)
                }
                .buttonStyle(.plain)
                .help("Show Sidebar")
            }

            breadcrumb
            Spacer(minLength: 0)

            HStack(spacing: 3) {
                StreamingPulseDot(
                    color: client.wsConnected ? Color(hex: 0x34C759) : Color(hex: 0xFFB020),
                    isActive: client.wsConnected
                )
                .frame(width: 16, height: 16)
            }
            .help(client.wsConnected ? "WebSocket connected" : "Offline")

            Menu {
                Button("New Conversation") { selection = .newChat }
                Button("Automations") { selection = .bots }
                Divider()
                Button("Settings…") { showSettings = true }
            } label: {
                Image(systemName: "ellipsis")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Theme.textSecondary)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()

            Button {
                showInspector.toggle()
            } label: {
                ZStack(alignment: .topTrailing) {
                    Image(systemName: "sidebar.right")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textSecondary)
                        .frame(width: 26, height: 26)
                    if !client.approvals.isEmpty {
                        Circle()
                            .fill(Color(hex: 0xFF453A))
                            .frame(width: 6, height: 6)
                            .offset(x: -3, y: 3)
                    }
                }
            }
            .buttonStyle(.plain)
            .help(showInspector ? "Hide Inspector" : "Show Inspector")
            .accessibilityLabel("Inspector")
            .accessibilityValue(showInspector ? "Shown" : "Hidden")
        }
        .padding(.horizontal, 14)
        .frame(height: 44)
        .background(Theme.canvas)
        .overlay(alignment: .bottom) {
            Rectangle().fill(Theme.borderSubtle).frame(height: 1)
        }
    }

    private var breadcrumb: some View {
        HStack(spacing: 7) {
            Text(workspaceTitle())
                .font(.system(size: 13))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(1)
            Text("/")
                .font(.system(size: 13))
                .foregroundStyle(Theme.textMuted)
            Text(conversationTitle)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.textPrimary)
                .lineLimit(1)
                .truncationMode(.tail)
        }
    }

    private var conversationTitle: String {
        switch selection ?? .newChat {
        case .run(let runId):
            return client.runs.first { $0.runId == runId }?.title ?? "Run"
        case .newChat:
            return "New Conversation"
        case .bots:
            return "Automations"
        }
    }

    private func workspaceTitle() -> String {
        if selection == .bots { return "Workspace" }
        if case .run(let runId) = selection,
           let workspace = client.runs.first(where: { $0.runId == runId })?.workspace,
           !workspace.isEmpty {
            return ZenForgeClient.workspaceName(of: workspace)
        }
        return currentWorkspaceLabel
    }

    @ViewBuilder
    private var detail: some View {
        switch selection ?? .newChat {
        case .run(let runId):
            MacChatView(
                client: client,
                runId: runId,
                chatModel: chatModel,
                workspaceName: workspaceTitle(),
                onOpenSettings: { showSettings = true },
                onSelectWorkspace: { chooseWorkspaceFolder() },
                onNewConversation: { selection = .newChat }
            )
        case .newChat:
            MacChatView(
                client: client,
                runId: nil,
                chatModel: chatModel,
                workspaceName: currentWorkspaceLabel,
                onOpenSettings: { showSettings = true },
                onSelectWorkspace: { chooseWorkspaceFolder() },
                onNewConversation: { selection = .newChat }
            )
        case .bots:
            MacBotsView(client: client, showCreateBot: $showCreateBot)
        }
    }

    // MARK: - Right Inspector

    private var inspector: some View {
        VStack(spacing: 0) {
            inspectorTabs
                .padding(.horizontal, 12)
                .padding(.top, 38)
                .padding(.bottom, 10)

            Rectangle().fill(Theme.border).frame(height: 1)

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
        .background(Theme.sidebar)
        .overlay(alignment: .leading) {
            Rectangle().fill(Theme.border).frame(width: 1)
        }
    }

    private var inspectorTabs: some View {
        HStack(spacing: 2) {
            ForEach(InspectorTab.allCases) { tab in
                let active = inspectorTab == tab
                Button {
                    inspectorTab = tab
                } label: {
                    Text(tab.title)
                        .font(.system(size: 12, weight: active ? .semibold : .regular))
                        .foregroundStyle(active ? Theme.textPrimary : Theme.textSecondary)
                        .padding(.horizontal, 8)
                        .frame(height: 26)
                        .frame(maxWidth: .infinity)
                        .background(active ? Theme.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 7))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(3)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 10))
        .hairline(Theme.border, radius: 10)
    }
}

private struct ConversationRow: View {
    let run: RunSummary
    let selected: Bool
    let running: Bool
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Text(run.title)
                    .font(.system(size: 13))
                    .foregroundStyle(selected ? Theme.textPrimary : Theme.textSecondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                if running {
                    StreamingPulseDot(color: Theme.accentBlue, isActive: true)
                        .frame(width: 16, height: 16)
                } else if let stamp = timestampLabel(run) {
                    Text(stamp)
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.textMuted)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 32)
            .frame(maxWidth: .infinity)
            .background(
                selected ? Theme.surfaceHover : (hovering ? Theme.surface.opacity(0.6) : .clear),
                in: RoundedRectangle(cornerRadius: 8)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }

    /// Prefers a live relative timestamp (`2m`, `15m`, `2h`) from the run's
    /// `updated_at`; falls back to the compact `seq` label when absent.
    private func timestampLabel(_ run: RunSummary) -> String? {
        if let updatedAt = run.updatedAt, let date = Self.parseTimestamp(updatedAt) {
            return relativeTime(date)
        }
        return seqLabel(run)
    }

    private func seqLabel(_ run: RunSummary) -> String? {
        guard run.seq > 0 else { return nil }
        if run.seq >= 1000 { return "\(run.seq / 1000)k" }
        return "\(run.seq)"
    }

    private static func parseTimestamp(_ raw: String) -> Date? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = iso.date(from: trimmed) { return date }
        iso.formatOptions = [.withInternetDateTime]
        if let date = iso.date(from: trimmed) { return date }
        // Epoch seconds/millis rendered as a bare number.
        if let seconds = Double(trimmed), seconds > 0 {
            return Date(timeIntervalSince1970: seconds > 1_000_000_000_000 ? seconds / 1000 : seconds)
        }
        return nil
    }
}

private struct MacApprovalsView: View {
    let client: ZenForgeClient

    var body: some View {
        ScrollView {
            if client.approvals.isEmpty {
                emptyState
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(client.approvals) { approval in
                        VStack(alignment: .leading, spacing: 10) {
                            ApprovalBanner(approval: approval)
                            HStack(spacing: 8) {
                                Spacer()
                                Button("Deny") {
                                    Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                                }
                                .buttonStyle(ThemeSecondaryButton())
                                Button("Approve") {
                                    Task { _ = try? await client.resolveApproval(id: approval.id, decision: .approved) }
                                }
                                .buttonStyle(ThemePrimaryButton())
                            }
                        }
                    }
                }
                .padding(12)
            }
        }
    }

    private var emptyState: some View {
        VStack(spacing: 8) {
            Image(systemName: "checkmark.shield")
                .font(.system(size: 20))
                .foregroundStyle(Theme.textMuted)
            Text("No Pending Approvals")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.textSecondary)
            Text("Runs that need your permission will show up here.")
                .font(.system(size: 11.5))
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 42)
        .padding(.horizontal, 20)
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
