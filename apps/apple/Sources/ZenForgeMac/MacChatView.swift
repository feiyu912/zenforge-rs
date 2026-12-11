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

    @Environment(ThemeManager.self) private var themeManager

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
        let p = themeManager.palette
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
        .background(p.canvas)
        .task(id: runId) { await load() }
        .onChange(of: runId) { _, _ in errorMessage = nil }
    }

    private var threadKey: String {
        "\(runId ?? "new")-\(thread.messages.count)-\(thread.live?.events.count ?? 0)"
    }

    // MARK: - Error banner

    private var errorBanner: some View {
        let p = themeManager.palette
        return HStack(spacing: 8) {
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
        .background(p.surface)
        .overlay(alignment: .bottom) {
            Rectangle().fill(p.borderSubtle).frame(height: 1)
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

            let live = runId.flatMap { client.liveRun($0) }
            let liveWorkItems = live.map { activityItems(from: $0.events) } ?? []
            let showLiveAssistant: Bool = {
                guard let live else { return false }
                if !live.isEOF { return !live.assistantText.isEmpty || !liveWorkItems.isEmpty }
                // After completion, only show live text if persisted history hasn't included it yet.
                return !live.assistantText.isEmpty && thread.messages.last?.role != "assistant"
            }()

            if thread.messages.isEmpty && !showLiveAssistant && liveWorkItems.isEmpty {
                emptyState
            }

            ForEach(Array(thread.messages.enumerated()), id: \.offset) { index, message in
                if message.role == "user" {
                    UserMessageRow(content: message.content)
                        .id("turn-\(index)")
                        .turnEntrance()
                } else {
                    VStack(alignment: .leading, spacing: 10) {
                        if index == thread.messages.count - 1 && !showLiveAssistant && !liveWorkItems.isEmpty {
                            WorkSummaryGroup(items: liveWorkItems)
                        }
                        AssistantBlock(
                            content: message.content,
                            artifacts: parseArtifactImages(from: message.content),
                            artifactURL: { client.artifactURL(id: $0) }
                        )
                    }
                    .turnEntrance()
                }
            }

            if showLiveAssistant, let live {
                VStack(alignment: .leading, spacing: 12) {
                    if !liveWorkItems.isEmpty {
                        WorkSummaryGroup(items: liveWorkItems)
                    }
                    if !live.assistantText.isEmpty {
                        AssistantBlock(
                            content: live.assistantText,
                            artifacts: parseArtifactImages(from: live.assistantText),
                            artifactURL: { client.artifactURL(id: $0) }
                        )
                    }
                }
                .id("live-turn")
            }

            if isStreaming {
                StreamingDots()
                    .padding(.leading, 2)
            }
            Color.clear.frame(height: 1).id("bottom")
        }
    }

    private var emptyState: some View {
        let p = themeManager.palette
        return Group {
            if runId == nil {
                Text("What can ZenForge help you build in \(ZenForgeClient.workspaceName(of: client.currentWorkspace))?")
                    .font(.system(size: 24, weight: .semibold))
                    .foregroundStyle(p.textPrimary)
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 560)
                    .frame(maxWidth: .infinity)
                    .padding(.top, 120)
            } else {
                VStack(spacing: 10) {
                    Text("Waiting for the run")
                        .font(.system(size: 22, weight: .semibold))
                        .foregroundStyle(p.textPrimary)
                    Text("Events from the server will stream in here.")
                        .font(.system(size: 14))
                        .foregroundStyle(p.textSecondary)
                }
                .frame(maxWidth: .infinity)
                .padding(.top, 80)
            }
        }
    }

    // MARK: - Composer

    private var composer: some View {
        let p = themeManager.palette
        return VStack(spacing: 0) {
            if !slashMatches.isEmpty {
                slashPalette
                    .frame(maxWidth: 740)
                    .padding(.horizontal, 24)
                    .padding(.bottom, 8)
                    .transition(.opacity.combined(with: .move(edge: .bottom)))
            }

            if !themeManager.theme.isLight {
                ComposerAmbientBackdrop(isStreaming: isStreaming)
                    .frame(height: 220)
                    .padding(.bottom, -220)
                    .mask(ambientMask)
                    .animation(.easeInOut(duration: 0.35), value: isStreaming)
            }

            VStack(spacing: 0) {
                TextEditor(text: $chatModel.draft)
                    .font(.system(size: 14))
                    .foregroundStyle(p.textPrimary)
                    .scrollContentBackground(.hidden)
                    .frame(minHeight: 44, maxHeight: 160)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 14)
                    .padding(.top, 12)
                    .padding(.bottom, 4)
                    .focused($composerFocused)
                    .iBeamCursor()
                    .overlay(alignment: .topLeading) {
                        if chatModel.draft.isEmpty {
                            Text("Ask anything, / for actions")
                                .font(.system(size: 14))
                                .foregroundStyle(p.textMuted)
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
            .background(p.surface, in: RoundedRectangle(cornerRadius: 20))
            .hairline(p.border, radius: 20)
            .shadow(color: .black.opacity(!themeManager.theme.isLight ? 0.5 : 0.12), radius: 22, x: 0, y: 10)
            .frame(maxWidth: 740)
            .padding(.horizontal, 24)
            .padding(.top, 8)

            composerStatusStrip
                .frame(maxWidth: 740)
                .padding(.horizontal, 24)
                .padding(.bottom, 18)
        }
    }

    private var composerStatusStrip: some View {
        let p = themeManager.palette
        return HStack(spacing: 6) {
            Image(systemName: "folder")
                .font(.system(size: 10))
            Text(ZenForgeClient.workspaceName(of: client.currentWorkspace))
                .font(.system(size: 11))
                .lineLimit(1)
            Text("  ·  ")
                .font(.system(size: 11))
            Image(systemName: "arrow.triangle.branch")
                .font(.system(size: 10))
            Text(client.runtimeConfig?.gitBranch ?? "—")
                .font(.system(size: 11))
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .foregroundStyle(p.textMuted)
        .padding(.top, 8)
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
        let p = themeManager.palette
        return HStack(spacing: 6) {
            Button {
                onSelectWorkspace()
            } label: {
                Image(systemName: "plus")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(p.textSecondary)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .pointingHandCursor()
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
                .foregroundStyle(p.textSecondary)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .background(p.surfaceHover, in: Capsule())
                .hairline(p.border, radius: 13)
            }
            .buttonStyle(.plain)
            .pointingHandCursor()
            .help("Model & reasoning")
            .popover(isPresented: $showModelPopover, arrowEdge: .bottom) {
                ModelQuickPopover(client: client, modelConfig: modelConfig) {
                    await refreshModelConfig()
                }
                .preferredColorScheme(themeManager.theme.colorScheme)
            }

            Spacer(minLength: 0)

            HStack(spacing: 4) {
                Image(systemName: "gauge.with.dots.needle.67percent")
                    .font(.system(size: 10.5))
                Text(client.formattedSessionTokens)
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .lineLimit(1)
            }
            .foregroundStyle(p.textSecondary)
            .padding(.horizontal, 9)
            .frame(height: 26)
            .background(p.surfaceHover, in: Capsule())
            .hairline(p.border, radius: 13)
            .help("Session tokens")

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
                .foregroundStyle(p.textSecondary)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .background(p.surfaceHover, in: Capsule())
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .pointingHandCursor()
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
                    .foregroundStyle(p.onAccent)
                    .frame(width: 30, height: 30)
                    .background(p.accentFill, in: Circle())
                    .opacity(canSend || isStreaming ? 1 : 0.35)
            }
            .buttonStyle(.plain)
            .pointingHandCursor()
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
            thread = ChatThread(messages: history.messages, live: client.liveRun(runId), liveIndices: [])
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
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 2) {
            ForEach(slashMatches) { command in
                SlashCommandRow(command: command) {
                    execute(command)
                }
            }
        }
        .padding(6)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 14))
        .hairline(p.border, radius: 14)
        .shadow(color: .black.opacity(!themeManager.theme.isLight ? 0.55 : 0.14), radius: 18, x: 0, y: 8)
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
    @Environment(ThemeManager.self) private var themeManager
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let p = themeManager.palette
        return Button(action: action) {
            Circle()
                .fill(hovering ? p.textSecondary : p.textMuted)
                .frame(width: 5, height: 5)
                .scaleEffect(hovering ? 1.35 : 1)
                .frame(width: 14, height: 14)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .onHover { hovering = $0 }
        .animation(.spring(response: 0.32, dampingFraction: 0.86), value: hovering)
        .help("Jump to turn")
    }
}

// MARK: - User message

private struct UserMessageRow: View {
    @Environment(ThemeManager.self) private var themeManager
    let content: String

    var body: some View {
        let p = themeManager.palette
        return HStack {
            Spacer(minLength: 60)
            Text(content)
                .font(.system(size: 14))
                .foregroundStyle(p.textPrimary)
                .lineSpacing(3)
                .textSelection(.enabled)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(p.surface, in: RoundedRectangle(cornerRadius: 16))
                .hairline(p.border, radius: 16)
        }
    }
}

// MARK: - Assistant message

private struct AssistantBlock: View {
    @Environment(ThemeManager.self) private var themeManager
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
        let p = themeManager.palette
        return HStack(spacing: 8) {
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(content, forType: .string)
            } label: {
                Image(systemName: "doc.on.doc")
                    .font(.system(size: 11))
                    .foregroundStyle(p.textMuted)
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .pointingHandCursor()
            .help("Copy message")
            Spacer(minLength: 0)
        }
    }
}

// MARK: - Work summary

/// Collapsible `Worked · N events` line revealing tool calls and reasoning.
private struct WorkSummaryGroup: View {
    @Environment(ThemeManager.self) private var themeManager
    let items: [ActivityItem]
    @State private var expanded = false

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 6) {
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
                    .foregroundStyle(p.textMuted)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .pointingHandCursor()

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
    @Environment(ThemeManager.self) private var themeManager
    let item: ActivityItem
    @State private var expanded = false

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: icon)
                        .font(.system(size: 10.5))
                        .foregroundStyle(item.isError ? Color(hex: 0xFF453A) : p.textMuted)
                    Text(item.title)
                        .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(p.textSecondary)
                        .lineLimit(1)
                    if item.detail != nil {
                        Image(systemName: expanded ? "chevron.down" : "chevron.right")
                            .font(.system(size: 8.5))
                            .foregroundStyle(p.textMuted)
                    }
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .pointingHandCursor()

            if expanded, let detail = item.detail {
                Text(detail)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(p.textSecondary)
                    .textSelection(.enabled)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(p.surface, in: RoundedRectangle(cornerRadius: 6))
                    .hairline(p.borderSubtle, radius: 6)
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
    @Environment(ThemeManager.self) private var themeManager

    func makeBody(configuration: Configuration) -> some View {
        let p = themeManager.palette
        return configuration.label
            .font(.system(size: 12.5, weight: .medium))
            .foregroundStyle(p.onAccent)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(p.accentFill.opacity(configuration.isPressed ? 0.78 : 1), in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle())
            .pointingHandCursor()
    }
}

/// Outlined secondary button.
struct ThemeSecondaryButton: ButtonStyle {
    @Environment(ThemeManager.self) private var themeManager

    func makeBody(configuration: Configuration) -> some View {
        let p = themeManager.palette
        return configuration.label
            .font(.system(size: 12.5))
            .foregroundStyle(p.textPrimary)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(
                (configuration.isPressed ? p.surfaceHover : p.surface),
                in: RoundedRectangle(cornerRadius: 7)
            )
            .hairline(p.border, radius: 7)
            .contentShape(Rectangle())
            .pointingHandCursor()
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
    @Environment(ThemeManager.self) private var themeManager
    let command: SlashCommand
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let p = themeManager.palette
        return Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: command.systemImage)
                    .font(.system(size: 11.5))
                    .foregroundStyle(hovering ? p.textPrimary : p.textSecondary)
                    .frame(width: 22, height: 22)
                    .background(p.surfaceHover, in: RoundedRectangle(cornerRadius: 6))
                Text(command.name)
                    .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                    .foregroundStyle(p.textPrimary)
                Text(command.title)
                    .font(.system(size: 12))
                    .foregroundStyle(p.textSecondary)
                    .lineLimit(1)
                Spacer(minLength: 8)
                Text(command.detail)
                    .font(.system(size: 11))
                    .foregroundStyle(p.textMuted)
                    .lineLimit(1)
            }
            .padding(.horizontal, 8)
            .frame(height: 32)
            .background(hovering ? p.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .onHover { hovering = $0 }
    }
}

// MARK: - Quick model & reasoning popover

struct ModelQuickPopover: View {
    @Environment(ThemeManager.self) private var themeManager
    let client: ZenForgeClient
    let modelConfig: ModelConfigView?
    let onChanged: () async -> Void

    @State private var config: ModelConfigView?
    @State private var errorMessage: String?
    @State private var busy = false

    private var reasoningOptions: [String] {
        let list = current?.supportedEfforts ?? client.modelConfigView?.supportedEfforts ?? []
        return list.isEmpty ? ["auto", "low", "medium", "high"] : list
    }

    private func effortLabel(_ raw: String) -> String {
        switch raw.lowercased() {
        case "off": return "Off"
        case "auto": return "Auto"
        case "low": return "Low"
        case "medium": return "Medium"
        case "high": return "High"
        case "xhigh": return "Extra High"
        case "max": return "Max"
        default: return raw.capitalized
        }
    }

    private var current: ModelConfigView? { config ?? modelConfig }

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 14) {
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
                        .foregroundStyle(p.textMuted)
                }
            }

            section("Reasoning Effort") {
                HStack(spacing: 4) {
                    ForEach(reasoningOptions, id: \.self) { option in
                        let active = (current?.reasoningEffort ?? "auto") == option
                        Button {
                            Task { await setReasoning(option) }
                        } label: {
                            Text(effortLabel(option))
                                .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                                .foregroundStyle(active ? p.textPrimary : p.textSecondary)
                                .lineLimit(1)
                                .minimumScaleFactor(0.8)
                                .frame(maxWidth: .infinity)
                                .frame(height: 26)
                                .background(active ? p.surfaceHover : p.surface, in: RoundedRectangle(cornerRadius: 7))
                                .hairline(active ? p.accentBlue : p.border, radius: 7)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .pointingHandCursor()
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
        .background(p.surface)
        .task {
            if let fetched = try? await client.modelConfig() { config = fetched }
        }
    }

    private func profileRow(_ profile: ModelProfileView) -> some View {
        let p = themeManager.palette
        let active = profile.active || profile.id == current?.activeProfile
        return Button {
            if !active { Task { await activate(profile) } }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: active ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 12))
                    .foregroundStyle(active ? p.accentBlue : p.textMuted)
                VStack(alignment: .leading, spacing: 1) {
                    Text(profile.name)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(p.textPrimary)
                        .lineLimit(1)
                    Text("\(profile.provider) · \(profile.model.isEmpty ? "default" : profile.model)")
                        .font(.system(size: 10.5))
                        .foregroundStyle(p.textMuted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .frame(height: 36)
            .background(active ? p.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .disabled(active || busy)
    }

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 7) {
            Text(title)
                .font(.system(size: 10.5, weight: .semibold))
                .textCase(.uppercase)
                .tracking(0.4)
                .foregroundStyle(p.textMuted)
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
