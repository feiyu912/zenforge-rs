import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacChatView: View {
    let client: ZenForgeClient
    let runId: String?
    @Bindable var chatModel: ChatModel

    @State private var thread = ChatThread()
    @State private var modelLabel = "—"
    @State private var errorMessage: String?

    private var isStreaming: Bool {
        guard let runId else { return false }
        return client.isStreaming(runId)
    }

    private var activeApprovals: [ApprovalRequest] {
        guard let runId else { return client.approvals }
        return client.approvals.filter { $0.runId == runId }
    }

    var body: some View {
        VStack(spacing: 0) {
            statusBar
            ComputerControlBar()
            Divider()
            ScrollViewReader { proxy in
                ScrollView {
                    chatContent
                        .padding(16)
                }
                .onChange(of: threadKey) { _, _ in
                    withAnimation(.easeOut(duration: 0.15)) {
                        proxy.scrollTo("bottom", anchor: .bottom)
                    }
                }
            }
            Divider()
            composer
        }
        .navigationTitle(title)
        .toolbar {
            if let errorMessage {
                ToolbarItem(placement: .automatic) {
                    Label(errorMessage, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                        .labelStyle(.titleAndIcon)
                        .font(.caption)
                }
            }
        }
        .task(id: runId) { await load() }
        .onChange(of: runId) { _, _ in errorMessage = nil }
    }

    private var title: String {
        guard let runId else { return "New Conversation" }
        return client.runs.first { $0.runId == runId }?.title ?? "Run"
    }

    private var threadKey: String {
        "\(runId ?? "new")-\(thread.messages.count)-\(thread.live?.events.count ?? 0)"
    }

    // MARK: - Status bar

    private var statusBar: some View {
        HStack(spacing: 12) {
            HStack(spacing: 6) {
                StatusDot(connected: client.wsConnected)
                Text(client.wsConnected ? "WS · Connected" : "Offline")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(client.wsConnected ? .primary : .secondary)
            }
            Divider().frame(height: 14)
            Label(modelLabel, systemImage: "cpu")
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            if isStreaming {
                HStack(spacing: 8) {
                    StreamingDots()
                    Text("Streaming")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Button("Cancel", role: .destructive) {
                        Task { await cancel() }
                    }
                    .controlSize(.small)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(.bar)
    }

    // MARK: - Thread

    @ViewBuilder
    private var chatContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !activeApprovals.isEmpty {
                VStack(spacing: 8) {
                    ForEach(activeApprovals) { approval in
                        VStack(spacing: 8) {
                            ApprovalBanner(approval: approval)
                            HStack {
                                Spacer()
                                Button("Deny", role: .destructive) {
                                    Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                                }
                                Button("Approve") {
                                    Task { try? await client.resolveApproval(id: approval.id, decision: .approved) }
                                }
                                .buttonStyle(.borderedProminent)
                            }
                        }
                    }
                }
            }

            if thread.messages.isEmpty && (thread.live?.events.isEmpty ?? true) {
                ContentUnavailableView {
                    Label(runId == nil ? "Start a Conversation" : "Run is Empty", systemImage: "bubble.left.and.text.bubble.right")
                } description: {
                    Text(runId == nil
                         ? "Type a prompt below to spawn a new run."
                         : "Waiting for events from the server.")
                }
                .frame(maxWidth: .infinity, minHeight: 320)
            }

            ForEach(Array(thread.messages.enumerated()), id: \.offset) { index, message in
                if thread.liveIndices.contains(index) {
                    VStack(alignment: .leading, spacing: 8) {
                        LiveObserver(live: thread.live) { live in
                            ForEach(activityItems(from: live.events)) { item in
                                ActivityItemRow(item: item)
                            }
                        }
                        MessageBubble(
                            role: message.role,
                            content: message.content,
                            images: message.role == "assistant" ? parseArtifactImages(from: message.content) : [],
                            artifactURL: { client.artifactURL(id: $0) }
                        )
                    }
                } else {
                    MessageBubble(
                        role: message.role,
                        content: message.content,
                        images: message.role == "assistant" ? parseArtifactImages(from: message.content) : [],
                        artifactURL: { client.artifactURL(id: $0) }
                    )
                }
            }

            if isStreaming, !(thread.live?.assistantText.isEmpty ?? true) {
                StreamingDots()
                    .padding(.leading, 12)
            }
            Color.clear.frame(height: 1).id("bottom")
        }
    }

    // MARK: - Composer

    private var composer: some View {
        VStack(spacing: 8) {
            TextEditor(text: $chatModel.draft)
                .font(.body)
                .scrollContentBackground(.hidden)
                .frame(minHeight: 56, maxHeight: 160)
                .padding(8)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))

            HStack {
                Text(runId == nil ? "Enter sends · creates a new run" : "Enter sends · continues this run")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
                Spacer()
                Button {
                    Task { await send() }
                } label: {
                    Label("Send", systemImage: "paperplane.fill")
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.return, modifiers: [.command])
                .disabled(chatModel.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !client.wsConnected)
            }
        }
        .padding(16)
    }

    // MARK: - Actions

    private func load() async {
        modelLabel = (try? await client.modelConfig().model) ?? "—"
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
        guard let targetRun = runId else {
            await chatModel.send(runId: nil)
            return
        }
        await chatModel.send(runId: targetRun)
        await load()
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
