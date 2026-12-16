import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacRootView: View {
    let client: ZenForgeClient

    @Environment(ThemeManager.self) private var themeManager
    private var themePalette: Theme.Palette { themeManager.palette }

    @State private var selection: Destination?
    @State private var showSettings = false
    @State private var showCreateBot = false
    @State private var showSidebar = true
    @State private var showInspector = true
    @State private var showSearch = false
    @State private var showWorkspacePopover = false
    @State private var sidebarWidth: CGFloat = 248
    @State private var inspectorWidth: CGFloat = 330
    @State private var searchText = ""
    @FocusState private var searchFocused: Bool
    @State private var inspectorTab: InspectorTab = .approvals
    @State private var chatModel: ChatModel

    enum Destination: Hashable {
        case newChat
        case run(String)
        case bots
        case extensions
    }

    enum ActivityRailItem: String, CaseIterable, Identifiable {
        case chat, automations, teams, extensions

        var id: String { rawValue }
        var title: String {
            switch self {
            case .chat: return "Chat"
            case .automations: return "Automations"
            case .teams: return "Teams"
            case .extensions: return "Extensions"
            }
        }
        var systemImage: String {
            switch self {
            case .chat: return "bubble.left.and.bubble.right"
            case .automations: return "clock"
            case .teams: return "person.3"
            case .extensions: return "puzzlepiece.extension"
            }
        }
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
        ZStack(alignment: .topLeading) {
            HStack(spacing: 0) {
                HStack(spacing: 0) {
                    activityRail
                        .frame(width: 48)
                    if showSidebar {
                        sidebar
                            .frame(width: sidebarWidth)
                            .transition(.opacity.combined(with: .move(edge: .leading)))
                    }
                }
                .background(themePalette.sidebar)
                .clipped()

                if showSidebar {
                    ResizableDivider(width: $sidebarWidth, range: 200...360, leadingEdge: true)
                } else {
                    Rectangle().fill(themePalette.border).frame(width: 1)
                }

                mainStage
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                if showInspector {
                    ResizableDivider(width: $inspectorWidth, range: 260...480, leadingEdge: false)
                    inspector
                        .frame(width: inspectorWidth)
                        .transition(.move(edge: .trailing).combined(with: .opacity))
                }
            }

            // macOS-native top-left sidebar toggle right next to traffic lights
            HStack(spacing: 4) {
                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                        showSidebar.toggle()
                    }
                } label: {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(themePalette.textSecondary)
                        .frame(width: 26, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(showSidebar ? "Hide Sidebar" : "Show Sidebar")
                .pointingHandCursor()

                if showSidebar {
                    Button {
                        withAnimation(.easeOut(duration: 0.15)) { showSearch.toggle() }
                    } label: {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(showSearch ? themePalette.textPrimary : themePalette.textSecondary)
                            .frame(width: 24, height: 24)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("Search Conversations")
                    .pointingHandCursor()
                }
            }
            .padding(.leading, 78)
            .padding(.top, 9)
        }
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: showSidebar)
        .animation(.spring(response: 0.28, dampingFraction: 0.88), value: showInspector)
        .background(themePalette.canvas)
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
        .onChange(of: showSearch) { _, isShowing in
            if isShowing {
                DispatchQueue.main.async { searchFocused = true }
            } else {
                searchFocused = false
                searchText = ""
            }
        }
        .onAppear {
            selection = selection ?? client.runs.first.map { .run($0.runId) } ?? .newChat
            Task {
                if client.skills.isEmpty { _ = try? await client.listSkills() }
                if client.mcpServers.isEmpty { _ = try? await client.listMcpServers() }
            }
        }
        .onChange(of: destinations) { _, newValue in
            if let selection, !newValue.contains(selection), case .run = selection {
                self.selection = .newChat
            }
            if self.selection == nil { self.selection = newValue.first }
        }
        .onChange(of: chatModel.lastCreatedRunId) { _, newRunId in
            if let newRunId {
                selection = .run(newRunId)
            }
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

    // MARK: - Activity Rail

    private var activityRail: some View {
        VStack(spacing: 0) {
            VStack(spacing: 4) {
                ForEach(ActivityRailItem.allCases) { item in
                    let active = isRailItemActive(item)
                    Button {
                        selectRailItem(item)
                    } label: {
                        Image(systemName: item.systemImage)
                            .font(.system(size: 14, weight: active ? .semibold : .regular))
                            .foregroundStyle(active ? themePalette.textPrimary : themePalette.textSecondary)
                            .frame(width: 32, height: 32)
                            .background(active ? themePalette.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(item.title)
                    .accessibilityLabel(item.title)
                    .pointingHandCursor()
                }
            }
            .padding(.vertical, 6)
            .padding(.horizontal, 4)
            .background(themePalette.surface.opacity(0.72), in: RoundedRectangle(cornerRadius: 12))
            .overlay(
                RoundedRectangle(cornerRadius: 12)
                    .strokeBorder(themePalette.borderSubtle, lineWidth: 1)
            )

            Spacer(minLength: 0)

            Button {
                showSettings = true
            } label: {
                Image(systemName: "gearshape")
                    .font(.system(size: 14, weight: .regular))
                    .foregroundStyle(themePalette.textSecondary)
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Settings")
            .accessibilityLabel("Settings")
            .pointingHandCursor()
        }
        .padding(.top, 44)
        .padding(.bottom, 12)
        .padding(.leading, 6)
        .frame(maxHeight: .infinity)
    }

    private func isRailItemActive(_ item: ActivityRailItem) -> Bool {
        switch item {
        case .chat: return selection != .bots && selection != .extensions
        case .automations: return selection == .bots
        case .teams: return showInspector && inspectorTab == .teams
        case .extensions: return selection == .extensions
        }
    }

    private func selectRailItem(_ item: ActivityRailItem) {
        switch item {
        case .chat:
            if selection == .bots || selection == .extensions { selection = .newChat }
        case .automations:
            selection = .bots
        case .teams:
            showInspector = true
            inspectorTab = .teams
        case .extensions:
            selection = .extensions
        }
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(spacing: 0) {
            sidebarHeader
            sidebarBody
        }
        .background(themePalette.sidebar)
    }

    private var sidebarHeader: some View {
        VStack(spacing: 10) {
            if showSearch {
                HStack(spacing: 4) {
                    TextField("Search…", text: $searchText)
                        .textFieldStyle(.plain)
                        .font(.system(size: 12.5))
                        .foregroundStyle(themePalette.textPrimary)
                        .focused($searchFocused)
                    if !searchText.isEmpty {
                        Button {
                            searchText = ""
                            searchFocused = true
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 11))
                                .foregroundStyle(themePalette.textMuted)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help("Clear Search")
                        .pointingHandCursor()
                    }
                }
                .padding(.horizontal, 10)
                .frame(height: 30)
                .background(themePalette.surface, in: RoundedRectangle(cornerRadius: 8))
                .hairline(themePalette.border, radius: 8)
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
                .foregroundStyle(themePalette.textPrimary)
                .padding(.horizontal, 10)
                .frame(height: 34)
                .frame(maxWidth: .infinity)
                .background(themePalette.surface, in: RoundedRectangle(cornerRadius: 8))
                .hairline(themePalette.border, radius: 8)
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
                .fill(themePalette.borderSubtle)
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
            .foregroundStyle(selected ? themePalette.textPrimary : themePalette.textSecondary)
            .padding(.horizontal, 8)
            .frame(height: 30)
            .frame(maxWidth: .infinity)
            .background(selected ? themePalette.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
    }

    private var workspaceMenuRow: some View {
        Button {
            showWorkspacePopover.toggle()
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
                    .foregroundStyle(themePalette.textMuted)
            }
            .foregroundStyle(themePalette.textSecondary)
            .padding(.horizontal, 8)
            .frame(height: 30)
            .frame(maxWidth: .infinity)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .help(client.currentWorkspace.isEmpty ? "Workspace" : client.currentWorkspace)
        .popover(isPresented: $showWorkspacePopover, arrowEdge: .trailing) {
            workspacePopover
                .environment(themeManager)
                .preferredColorScheme(themeManager.theme.colorScheme)
        }
    }

    private var workspacePopover: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Workspaces")
                .font(.system(size: 11, weight: .semibold))
                .textCase(.uppercase)
                .foregroundStyle(themePalette.textMuted)
                .padding(.horizontal, 8)
                .padding(.top, 4)
            if client.knownWorkspaces.isEmpty {
                Text("No recent workspaces")
                    .font(.system(size: 12))
                    .foregroundStyle(themePalette.textMuted)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
            } else {
                ForEach(client.knownWorkspaces, id: \.self) { path in
                    Button {
                        showWorkspacePopover = false
                        Task { await switchWorkspace(to: path) }
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: path == client.currentWorkspace ? "checkmark" : "folder")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(path == client.currentWorkspace ? themePalette.accentBlue : themePalette.textMuted)
                                .frame(width: 14)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(ZenForgeClient.workspaceName(of: path))
                                    .font(.system(size: 12.5, weight: path == client.currentWorkspace ? .semibold : .regular))
                                    .foregroundStyle(themePalette.textPrimary)
                                    .lineLimit(1)
                                Text(path)
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(themePalette.textMuted)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .pointingHandCursor()
                }
            }
            Rectangle().fill(themePalette.borderSubtle).frame(height: 1).padding(.vertical, 4)
            Button {
                showWorkspacePopover = false
                chooseWorkspaceFolder()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: "folder.badge.plus")
                        .font(.system(size: 12))
                        .frame(width: 14)
                    Text("Choose Folder…")
                        .font(.system(size: 12.5))
                    Spacer(minLength: 0)
                }
                .foregroundStyle(themePalette.textPrimary)
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .pointingHandCursor()
        }
        .padding(8)
        .frame(width: 280)
        .background(themePalette.sidebar)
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
                    .foregroundStyle(themePalette.textMuted)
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
            Rectangle().fill(themePalette.border).frame(height: 1)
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
                .foregroundStyle(themePalette.textSecondary)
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
        .background(themePalette.canvas)
    }

    private var topHeader: some View {
        HStack(spacing: 10) {
            if !showSidebar {
                // Leave room for the pinned top-left sidebar toggle next to traffic lights.
                Color.clear.frame(width: 64, height: 1)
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
                    .foregroundStyle(themePalette.textSecondary)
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
                        .foregroundStyle(themePalette.textSecondary)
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
        .background(themePalette.canvas)
        .overlay(alignment: .bottom) {
            Rectangle().fill(themePalette.borderSubtle).frame(height: 1)
        }
    }

    private var breadcrumb: some View {
        HStack(spacing: 7) {
            Text(workspaceTitle())
                .font(.system(size: 13))
                .foregroundStyle(themePalette.textMuted)
                .lineLimit(1)
            Text("/")
                .font(.system(size: 13))
                .foregroundStyle(themePalette.textMuted)
            Text(conversationTitle)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(themePalette.textPrimary)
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
        case .extensions:
            return "Extensions"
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
        case .extensions:
            MacExtensionsView(client: client)
                .padding(14)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .background(themePalette.canvas)
        }
    }

    // MARK: - Right Inspector

    private var inspector: some View {
        VStack(spacing: 0) {
            inspectorTabs
                .padding(.horizontal, 12)
                .padding(.top, 38)
                .padding(.bottom, 10)

            Rectangle().fill(themePalette.border).frame(height: 1)

            MacRightContextPanel(client: client) {
                showInspector = true
                inspectorTab = .teams
            }
            .environment(themeManager)
            .frame(height: 320)

            Rectangle().fill(themePalette.border).frame(height: 1)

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
        .background(themePalette.sidebar)
        .overlay(alignment: .leading) {
            Rectangle().fill(themePalette.border).frame(width: 1)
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
                        .foregroundStyle(active ? themePalette.textPrimary : themePalette.textSecondary)
                        .padding(.horizontal, 8)
                        .frame(height: 26)
                        .frame(maxWidth: .infinity)
                        .background(active ? themePalette.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 7))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(3)
        .background(themePalette.surface, in: RoundedRectangle(cornerRadius: 10))
        .hairline(themePalette.border, radius: 10)
    }
}

private struct ConversationRow: View {
    let run: RunSummary
    let selected: Bool
    let running: Bool
    let action: () -> Void

    @Environment(ThemeManager.self) private var themeManager
    private var themePalette: Theme.Palette { themeManager.palette }

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Text(run.title)
                    .font(.system(size: 13))
                    .foregroundStyle(selected ? themePalette.textPrimary : themePalette.textSecondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                if running {
                    StreamingPulseDot(color: themePalette.accentBlue, isActive: true)
                        .frame(width: 16, height: 16)
                } else if let stamp = timestampLabel(run) {
                    Text(stamp)
                        .font(.system(size: 11))
                        .foregroundStyle(themePalette.textMuted)
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 32)
            .frame(maxWidth: .infinity)
            .background(
                selected ? themePalette.surfaceHover : (hovering ? themePalette.surface.opacity(0.6) : .clear),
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

    @Environment(ThemeManager.self) private var themeManager
    private var themePalette: Theme.Palette { themeManager.palette }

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
                .foregroundStyle(themePalette.textMuted)
            Text("No Pending Approvals")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(themePalette.textSecondary)
            Text("Runs that need your permission will show up here.")
                .font(.system(size: 11.5))
                .foregroundStyle(themePalette.textMuted)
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
    var lastCreatedRunId: String?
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
                client.subscribeRun(runId: runId, afterSeq: client.liveRun(runId)?.events.last?.seq)
            } else {
                let created = try await client.createRun(prompt: prompt)
                client.subscribeRun(runId: created.runId)
                lastCreatedRunId = created.runId
                _ = try? await client.listRuns()
            }
        } catch {
            draft = prompt
        }
    }
}
