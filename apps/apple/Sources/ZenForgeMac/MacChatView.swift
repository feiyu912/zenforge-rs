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

    @State private var thread = ChatThread()
    @State private var modelLabel = "—"
    @State private var errorMessage: String?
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
                onOpenSettings()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "sparkle")
                        .font(.system(size: 11))
                    Text(modelLabel)
                        .font(.system(size: 12))
                        .lineLimit(1)
                }
                .foregroundStyle(Theme.textSecondary)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .background(Theme.surfaceHover, in: Capsule())
                .hairline(Theme.border, radius: 13)
            }
            .buttonStyle(.plain)
            .help("Model settings")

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
        modelLabel = (try? await client.modelConfig().model) ?? modelLabel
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
