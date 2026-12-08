import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacChatView: View {
    let client: ZenForgeClient
    let runId: String?
    @Bindable var chatModel: ChatModel
    var workspaceName: String = "Workspace"
    var onOpenSettings: () -> Void = {}
    var onSelectWorkspace: () -> Void = {}
    var onNewConversation: () -> Void = {}

    @State private var thread = ChatThread()
    @State private var modelLabel = "—"
    @State private var errorMessage: String?
    @State private var showModelPopover = false
    @State private var modelConfig: ModelConfigView?
    @FocusState private var composerFocused: Bool

    private var isStreaming: Bool {
        guard let runId else { return false }
        return client.isStreaming(runId)
    }

    private var activeApprovals: [ApprovalRequest] {
        guard let runId else { return client.approvals }
        return client.approvals.filter { $0.runId == runId }
    }

    /// Indices of `thread.messages` that are user turns, used for the jump rail.
    private var userTurnIndices: [Int] {
        thread.messages.indices.filter { thread.messages[$0].role == "user" }
    }

    /// Matches the composer draft against the `/` slash command palette.
    private var slashQuery: String? {
        let trimmed = chatModel.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.dropFirst().contains(" ") else { return nil }
        return String(trimmed.dropFirst()).lowercased()
    }

    private var slashMatches: [SlashCommand] {
        guard let query = slashQuery else { return [] }
        if query.isEmpty { return SlashCommand.all }
        return SlashCommand.all.filter {
            $0.name.lowercased().contains(query) || $0.keywords.contains(query)
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            if errorMessage != nil {
                errorBanner
            }
            ScrollViewReader { proxy in
                ZStack(alignment: .topLeading) {
                    ScrollView {
                        chatContent
                            .padding(.horizontal, 32)
                            .padding(.vertical, 20)
                            .frame(maxWidth: 780, alignment: .leading)
                            .frame(maxWidth: .infinity)
                    }
                    .scrollIndicators(.hidden)

                    if userTurnIndices.count > 1 {
                        turnRail(proxy: proxy)
                    }
                }
                .onChange(of: threadKey) { _, _ in
                    withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                        proxy.scrollTo("bottom", anchor: .bottom)
                    }
                }
            }
            composer
        }
        .background(Theme.canvas)
        .task(id: runId) { await load() }
        .onChange(of: runId) { _, _ in errorMessage = nil }
    }

    private var threadKey: String {
        "\(runId ?? "new")-\(thread.messages.count)-\(thread.live?.events.count ?? 0)"
    }

    // MARK: - Error banner

    private var errorBanner: some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle")
                .font(.system(size: 11.5))
            Text(errorMessage ?? "")
                .font(.system(size: 12))
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .foregroundStyle(Color(hex: 0xFFB020))
        .padding(.horizontal, 14)
        .frame(height: 30)
        .background(Theme.surface)
        .overlay(alignment: .bottom) {
            Rectangle().fill(Theme.borderSubtle).frame(height: 1)
        }
    }

    // MARK: - Turn jump rail

    private func turnRail(proxy: ScrollViewProxy) -> some View {
        VStack(spacing: 9) {
            ForEach(Array(userTurnIndices.enumerated()), id: \.element) { _, index in
                TurnRailDot {
                    withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                        proxy.scrollTo("turn-\(index)", anchor: .top)
                    }
                }
            }
        }
        .padding(.leading, 10)
        .padding(.top, 32)
    }

    // MARK: - Thread

    @ViewBuilder
    private var chatContent: some View {
        LazyVStack(alignment: .leading, spacing: 24) {
            if !activeApprovals.isEmpty {
                VStack(spacing: 8) {
                    ForEach(activeApprovals) { approval in
                        VStack(spacing: 8) {
                            ApprovalBanner(approval: approval)
                            HStack(spacing: 8) {
                                Spacer()
                                Button("Deny") {
                                    Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                                }
                                .buttonStyle(ThemeSecondaryButton())
                                Button("Approve") {
                                    Task { try? await client.resolveApproval(id: approval.id, decision: .approved) }
                                }
                                .buttonStyle(ThemePrimaryButton())
                            }
                        }
                    }
                }
            }

            if thread.messages.isEmpty && (thread.live?.events.isEmpty ?? true) {
                emptyState
            }

            ForEach(Array(thread.messages.enumerated()), id: \.offset) { index, message in
                if thread.liveIndices.contains(index) {
                    // Live assistant turn: work log + streamed text.
                    VStack(alignment: .leading, spacing: 12) {
                        if let live = thread.live, !live.events.isEmpty {
                            WorkSummaryGroup(items: activityItems(from: live.events))
                        }
                        AssistantBlock(
                            content: message.content,
                            artifacts: parseArtifactImages(from: message.content),
                            artifactURL: { client.artifactURL(id: $0) }
                        )
                    }
                    .turnEntrance()
                } else if message.role == "user" {
                    UserMessageRow(content: message.content)
                        .id("turn-\(index)")
                        .turnEntrance()
                } else {
                    AssistantBlock(
                        content: message.content,
                        artifacts: parseArtifactImages(from: message.content),
                        artifactURL: { client.artifactURL(id: $0) }
                    )
                    .turnEntrance()
                }
            }

            if isStreaming {
                StreamingDots()
                    .padding(.leading, 2)
            }
            Color.clear.frame(height: 1).id("bottom")
        }
    }

    private var emptyState: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(runId == nil ? "Start a conversation" : "Waiting for the run")
                .font(.system(size: 22, weight: .semibold))
                .foregroundStyle(Theme.textPrimary)
            Text(runId == nil
                 ? "Ask anything below to spawn a new run."
                 : "Events from the server will stream in here.")
                .font(.system(size: 14))
                .foregroundStyle(Theme.textSecondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.top, 80)
    }

    // MARK: - Composer

    private var composer: some View {
        VStack(spacing: 0) {
            if !slashMatches.isEmpty {
                slashPalette
                    .frame(maxWidth: 740)
                    .padding(.horizontal, 24)
                    .padding(.bottom, 8)
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }

            ComposerAmbientBackdrop(isStreaming: isStreaming)
                .frame(height: 220)
                .padding(.bottom, -220)
                .mask(ambientMask)
                .animation(.easeInOut(duration: 0.35), value: isStreaming)

            VStack(spacing: 0) {
                TextEditor(text: $chatModel.draft)
                    .font(.system(size: 14))
                    .foregroundStyle(Theme.textPrimary)
                    .scrollContentBackground(.hidden)
                    .frame(minHeight: 44, maxHeight: 160)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 14)
                    .padding(.top, 12)
                    .padding(.bottom, 4)
                    .focused($composerFocused)
                    .overlay(alignment: .topLeading) {
                        if chatModel.draft.isEmpty {
                            Text("Ask anything, / for actions")
                                .font(.system(size: 14))
                                .foregroundStyle(Theme.textMuted)
                                .padding(.horizontal, 19)
                                .padding(.top, 12)
                                .allowsHitTesting(false)
                        }
                    }
                    .onKeyPress(phases: .down) { key in
                        if key.key == .return && !key.modifiers.contains(.shift) {
                            if !key.modifiers.contains(.option) {
                                Task { await send() }
                                return .handled
                            }
                        }
                        return .ignored
                    }

                composerActions
                    .padding(.horizontal, 10)
                    .padding(.bottom, 10)
            }
            .background(Theme.surface, in: RoundedRectangle(cornerRadius: 20))
            .hairline(Theme.border, radius: 20)
            .shadow(color: .black.opacity(0.5), radius: 22, x: 0, y: 10)
            .frame(maxWidth: 740)
            .padding(.horizontal, 24)
            .padding(.top, 8)
            .padding(.bottom, 18)
        }
    }

    private var ambientMask: some View {
        LinearGradient(
            stops: [
                .init(color: .clear, location: 0.0),
                .init(color: .white, location: 0.16),
                .init(color: .white, location: 0.58),
                .init(color: .clear, location: 1.0),
            ],
            startPoint: .top,
            endPoint: .bottom
        )
        .modifier(SideEdgeFade())
        .allowsHitTesting(false)
    }

    private var composerActions: some View {
        HStack(spacing: 6) {
            Button {
                onSelectWorkspace()
            } label: {
                Image(systemName: "plus")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textSecondary)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Add workspace")

            Button {
                Task { await refreshModelConfig() }
                withAnimation(.spring(response: 0.3, dampingFraction: 0.86)) {
                    showModelPopover.toggle()
                }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "sparkle")
                        .font(.system(size: 11))
                    Text(modelLabel)
                        .font(.system(size: 12))
                        .lineLimit(1)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 7.5, weight: .semibold))
                        .opacity(0.7)
                }
                .foregroundStyle(Theme.textSecondary)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .background(Theme.surfaceHover, in: Capsule())
                .hairline(Theme.border, radius: 13)
            }
            .buttonStyle(.plain)
            .help("Model & reasoning")
            .popover(isPresented: $showModelPopover, arrowEdge: .bottom) {
                ModelQuickPopover(client: client, modelConfig: modelConfig) {
                    await refreshModelConfig()
                }
                .preferredColorScheme(.dark)
            }

            Spacer(minLength: 0)

            Menu {
                ForEach(client.knownWorkspaces, id: \.self) { path in
                    Button {
                        Task {
                            _ = try? await client.setWorkspace(path)
                            _ = try? await client.listRuns()
                        }
                    } label: {
                        Text(ZenForgeClient.workspaceName(of: path))
                    }
                }
                Divider()
                Button("Choose Folder…") { onSelectWorkspace() }
            } label: {
                HStack(spacing: 4) {
                    Text(workspaceName)
                        .font(.system(size: 12))
                        .lineLimit(1)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 8.5, weight: .semibold))
                }
                .foregroundStyle(Theme.textSecondary)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .background(Theme.surfaceHover, in: Capsule())
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .help("Workspace")

            Button {
                if isStreaming {
                    Task { await cancel() }
                } else {
                    Task { await send() }
                }
            } label: {
                Image(systemName: isStreaming ? "square.fill" : "arrow.up")
                    .font(.system(size: isStreaming ? 9 : 12.5, weight: .bold))
                    .foregroundStyle(Color.black)
                    .frame(width: 30, height: 30)
                    .background(Color.white, in: Circle())
                    .opacity(canSend || isStreaming ? 1 : 0.35)
            }
            .buttonStyle(.plain)
            .disabled(!canSend && !isStreaming)
            .help(isStreaming ? "Stop" : "Send")
        }
    }

    private var canSend: Bool {
        !chatModel.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && client.wsConnected
    }

    // MARK: - Actions

    private func load() async {
        await refreshModelConfig()
        guard let runId else {
            thread = ChatThread()
            return
        }
        do {
            let history = try await client.openRun(runId)
            var messages = history.messages
            var liveIndices = Set<Int>()
            if let text = client.liveRun(runId)?.assistantText, !text.isEmpty {
                messages.append(HistoryMessage(role: "assistant", content: text))
                liveIndices.insert(messages.count - 1)
            }
            thread = ChatThread(messages: messages, live: client.liveRun(runId), liveIndices: liveIndices)
        } catch {
            errorMessage = "Could not load run: \(error.localizedDescription)"
        }
    }

    private func refreshModelConfig() async {
        guard let config = try? await client.modelConfig() else { return }
        modelConfig = config
        updateModelLabel(from: config)
    }

    private func updateModelLabel(from config: ModelConfigView) {
        let active = config.profiles.first(where: { $0.active || $0.id == config.activeProfile })
        let effort = config.reasoningEffort.isEmpty ? "auto" : config.reasoningEffort
        if let active {
            let name = active.model.isEmpty ? active.provider : active.model
            modelLabel = "\(name) · \(effort)"
        } else {
            modelLabel = "\(config.model.isEmpty ? config.provider : config.model) · \(effort)"
        }
    }

    // MARK: - Slash commands

    private var slashPalette: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(slashMatches) { command in
                SlashCommandRow(command: command) {
                    execute(command)
                }
            }
        }
        .padding(6)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 14))
        .hairline(Theme.border, radius: 14)
        .shadow(color: .black.opacity(0.55), radius: 18, x: 0, y: 8)
        .animation(.easeOut(duration: 0.14), value: slashQuery)
    }

    private func execute(_ command: SlashCommand) {
        chatModel.draft = ""
        switch command.id {
        case "new":
            onNewConversation()
        case "bots":
            NotificationCenter.default.post(name: .zenforgeOpenBots, object: nil)
        case "team":
            NotificationCenter.default.post(name: .zenforgeOpenInspector, object: "teams")
        case "artifacts":
            NotificationCenter.default.post(name: .zenforgeOpenInspector, object: "artifacts")
        case "desktop":
            NotificationCenter.default.post(name: .zenforgeOpenInspector, object: "desktop")
        case "settings":
            onOpenSettings()
        case "cancel":
            if isStreaming { Task { await cancel() } }
        default:
            break
        }
    }

    private func send() async {
        guard !chatModel.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        if let targetRun = runId {
            await chatModel.send(runId: targetRun)
            await load()
        } else {
            await chatModel.send(runId: nil)
        }
    }

    private func cancel() async {
        guard let runId else { return }
        do {
            try await client.cancelRun(runId: runId)
        } catch {
            errorMessage = "Cancel failed: \(error.localizedDescription)"
        }
    }
}

// MARK: - Ambient mask helper

/// Fades left/right edges of the composer ambiance into the canvas.
private struct SideEdgeFade: ViewModifier {
    func body(content: Content) -> some View {
        content.mask(
            LinearGradient(
                stops: [
                    .init(color: .clear, location: 0.0),
                    .init(color: .white, location: 0.05),
                    .init(color: .white, location: 0.95),
                    .init(color: .clear, location: 1.0),
                ],
                startPoint: .leading,
                endPoint: .trailing
            )
        )
    }
}

// MARK: - Turn entrance

private struct TurnEntrance: ViewModifier {
    @State private var appeared = false

    func body(content: Content) -> some View {
        content
            .opacity(appeared ? 1 : 0)
            .offset(y: appeared ? 0 : 6)
            .onAppear {
                withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                    appeared = true
                }
            }
    }
}

private extension View {
    func turnEntrance() -> some View {
        modifier(TurnEntrance())
    }
}

// MARK: - Turn jump rail dot

private struct TurnRailDot: View {
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Circle()
                .fill(hovering ? Theme.textSecondary : Theme.textMuted)
                .frame(width: 5, height: 5)
                .scaleEffect(hovering ? 1.35 : 1)
                .frame(width: 14, height: 14)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.32, dampingFraction: 0.86), value: hovering)
        .help("Jump to turn")
    }
}

// MARK: - User message

private struct UserMessageRow: View {
    let content: String

    var body: some View {
        HStack {
            Spacer(minLength: 60)
            Text(content)
                .font(.system(size: 14))
                .foregroundStyle(Theme.textPrimary)
                .lineSpacing(3)
                .textSelection(.enabled)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Theme.surface, in: RoundedRectangle(cornerRadius: 16))
                .hairline(Theme.border, radius: 16)
        }
    }
}

// MARK: - Assistant message

private struct AssistantBlock: View {
    let content: String
    let artifacts: [ArtifactImageRef]
    let artifactURL: (String) -> URL?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !content.isEmpty {
                MarkdownTextView(text: content)
            }

            ForEach(artifacts) { ref in
                AuthenticatedAsyncImage(url: artifactURL(ref.id))
                    .frame(maxWidth: 420, alignment: .leading)
            }

            footer
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var footer: some View {
        HStack(spacing: 8) {
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(content, forType: .string)
            } label: {
                Image(systemName: "doc.on.doc")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textMuted)
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Copy message")
            Spacer(minLength: 0)
        }
    }
}

// MARK: - Work summary

/// Collapsible `Worked · N events` line revealing tool calls and reasoning.
private struct WorkSummaryGroup: View {
    let items: [ActivityItem]
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if !items.isEmpty {
                Button {
                    withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() }
                } label: {
                    HStack(spacing: 5) {
                        Text("Worked · \(items.count) \(items.count == 1 ? "event" : "events")")
                            .font(.system(size: 12))
                        Image(systemName: expanded ? "chevron.down" : "chevron.right")
                            .font(.system(size: 9, weight: .semibold))
                    }
                    .foregroundStyle(Theme.textMuted)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if expanded {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(items) { item in
                            ActivityRow(item: item)
                        }
                    }
                    .padding(.leading, 2)
                }
            }
        }
    }
}

private struct ActivityRow: View {
    let item: ActivityItem
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: icon)
                        .font(.system(size: 10.5))
                        .foregroundStyle(item.isError ? Color(hex: 0xFF453A) : Theme.textMuted)
                    Text(item.title)
                        .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(Theme.textSecondary)
                        .lineLimit(1)
                    if item.detail != nil {
                        Image(systemName: expanded ? "chevron.down" : "chevron.right")
                            .font(.system(size: 8.5))
                            .foregroundStyle(Theme.textMuted)
                    }
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if expanded, let detail = item.detail {
                Text(detail)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(Theme.textSecondary)
                    .textSelection(.enabled)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.surface, in: RoundedRectangle(cornerRadius: 6))
                    .hairline(Theme.borderSubtle, radius: 6)
            }
        }
    }

    private var icon: String {
        switch item.kind {
        case .tool: return item.isError ? "xmark.octagon" : "wrench.and.screwdriver"
        case .reasoning: return "sparkles"
        }
    }
}

// MARK: - Shared button styles

/// Filled primary button used in approvals and sheets.
struct ThemePrimaryButton: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12.5, weight: .medium))
            .foregroundStyle(Color.black)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(Color.white.opacity(configuration.isPressed ? 0.78 : 1), in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle())
    }
}

/// Outlined secondary button.
struct ThemeSecondaryButton: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12.5))
            .foregroundStyle(Theme.textPrimary)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(
                (configuration.isPressed ? Theme.surfaceHover : Theme.surface),
                in: RoundedRectangle(cornerRadius: 7)
            )
            .hairline(Theme.border, radius: 7)
            .contentShape(Rectangle())
    }
}

// MARK: - Slash commands

extension Notification.Name {
    static let zenforgeOpenBots = Notification.Name("zenforge.openBots")
    static let zenforgeOpenInspector = Notification.Name("zenforge.openInspector")
}

struct SlashCommand: Identifiable, Hashable {
    let id: String
    let name: String
    let title: String
    let detail: String
    let systemImage: String
    let keywords: String

    static let all: [SlashCommand] = [
        SlashCommand(id: "new", name: "/new", title: "New conversation", detail: "Start a fresh thread", systemImage: "plus", keywords: "create fresh chat"),
        SlashCommand(id: "bots", name: "/bots", title: "Automations", detail: "Open scheduled bots", systemImage: "cpu", keywords: "bot automation schedule"),
        SlashCommand(id: "team", name: "/team", title: "Teams", detail: "Open multi-agent teams", systemImage: "person.3", keywords: "team agents"),
        SlashCommand(id: "artifacts", name: "/artifacts", title: "Artifacts", detail: "Browse generated files", systemImage: "photo.on.rectangle", keywords: "files images"),
        SlashCommand(id: "desktop", name: "/desktop", title: "Desktop control", detail: "Computer use status", systemImage: "desktopcomputer", keywords: "computer screenshot"),
        SlashCommand(id: "settings", name: "/settings", title: "Settings", detail: "Models, web search, devices", systemImage: "gearshape", keywords: "config preferences"),
        SlashCommand(id: "cancel", name: "/cancel", title: "Cancel run", detail: "Stop the streaming run", systemImage: "square.fill", keywords: "stop abort"),
    ]
}

private struct SlashCommandRow: View {
    let command: SlashCommand
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: command.systemImage)
                    .font(.system(size: 11.5))
                    .foregroundStyle(hovering ? Theme.textPrimary : Theme.textSecondary)
                    .frame(width: 22, height: 22)
                    .background(Theme.surfaceHover, in: RoundedRectangle(cornerRadius: 6))
                Text(command.name)
                    .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Theme.textPrimary)
                Text(command.title)
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
                Spacer(minLength: 8)
                Text(command.detail)
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textMuted)
                    .lineLimit(1)
            }
            .padding(.horizontal, 8)
            .frame(height: 32)
            .background(hovering ? Theme.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

// MARK: - Quick model & reasoning popover

struct ModelQuickPopover: View {
    let client: ZenForgeClient
    let modelConfig: ModelConfigView?
    let onChanged: () async -> Void

    @State private var config: ModelConfigView?
    @State private var errorMessage: String?
    @State private var busy = false

    private let reasoningOptions = ["auto", "low", "medium", "high"]

    private var current: ModelConfigView? { config ?? modelConfig }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            section("Model Profile") {
                if let profiles = current?.profiles, !profiles.isEmpty {
                    VStack(spacing: 4) {
                        ForEach(profiles) { profile in
                            profileRow(profile)
                        }
                    }
                } else {
                    Text("No profiles")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.textMuted)
                }
            }

            section("Reasoning Effort") {
                HStack(spacing: 4) {
                    ForEach(reasoningOptions, id: \.self) { option in
                        let active = (current?.reasoningEffort ?? "auto") == option
                        Button {
                            Task { await setReasoning(option) }
                        } label: {
                            Text(option.capitalized)
                                .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                                .foregroundStyle(active ? Theme.textPrimary : Theme.textSecondary)
                                .frame(maxWidth: .infinity)
                                .frame(height: 26)
                                .background(active ? Theme.surfaceHover : Theme.surface, in: RoundedRectangle(cornerRadius: 7))
                                .hairline(active ? Theme.accentBlue : Theme.border, radius: 7)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            if let errorMessage {
                Text(errorMessage)
                    .font(.system(size: 11))
                    .foregroundStyle(Color(hex: 0xFF453A))
                    .lineLimit(2)
            }
        }
        .padding(14)
        .frame(width: 300)
        .background(Theme.surface)
        .task {
            if let fetched = try? await client.modelConfig() { config = fetched }
        }
    }

    private func profileRow(_ profile: ModelProfileView) -> some View {
        let active = profile.active || profile.id == current?.activeProfile
        return Button {
            if !active { Task { await activate(profile) } }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: active ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 12))
                    .foregroundStyle(active ? Theme.accentBlue : Theme.textMuted)
                VStack(alignment: .leading, spacing: 1) {
                    Text(profile.name)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(Theme.textPrimary)
                        .lineLimit(1)
                    Text("\(profile.provider) · \(profile.model.isEmpty ? "default" : profile.model)")
                        .font(.system(size: 10.5))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .frame(height: 36)
            .background(active ? Theme.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(active || busy)
    }

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            Text(title)
                .font(.system(size: 10.5, weight: .semibold))
                .textCase(.uppercase)
                .tracking(0.4)
                .foregroundStyle(Theme.textMuted)
            content()
        }
    }

    private func activate(_ profile: ModelProfileView) async {
        errorMessage = nil
        busy = true
        defer { busy = false }
        do {
            config = try await client.activateModelProfile(id: profile.id)
            await onChanged()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func setReasoning(_ effort: String) async {
        errorMessage = nil
        busy = true
        defer { busy = false }
        do {
            config = try await client.setReasoningEffort(effort)
            await onChanged()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
