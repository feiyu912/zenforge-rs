import SwiftUI
import ZenForgeKit

// Shared multi-agent team UI: preset selector, run button, DAG task cards,
// and the shared MessageBoard timeline. Used by both the macOS and iOS apps.

// MARK: - Presets

/// A named team task DAG the user can run with one click.
public struct TeamPreset: Identifiable, Hashable, Sendable {
    public let id: String
    public let name: String
    public let tasks: [TeamTaskSpecInput]

    public init(id: String, name: String, tasks: [TeamTaskSpecInput]) {
        self.id = id
        self.name = name
        self.tasks = tasks
    }

    /// Research → Critique → Synthesize DAG.
    public static let researchCritiqueSynthesize = TeamPreset(
        id: "research-critique-synthesize",
        name: "Research + Critique + Synthesize",
        tasks: [
            TeamTaskSpecInput(
                id: "research",
                role: "researcher",
                prompt: "Research the topic thoroughly and collect key sources and facts."
            ),
            TeamTaskSpecInput(
                id: "critique",
                role: "critic",
                prompt: "Critique the research findings, call out gaps and weak claims.",
                dependsOn: ["research"]
            ),
            TeamTaskSpecInput(
                id: "synthesize",
                role: "synthesizer",
                prompt: "Synthesize the research and critique into a final answer.",
                dependsOn: ["research", "critique"]
            ),
        ]
    )

    /// The built-in presets offered by the team picker.
    public static let builtIns: [TeamPreset] = [.researchCritiqueSynthesize]
}

// MARK: - Status badge

private func teamStatusColor(_ status: String) -> Color {
    switch status {
    case "succeeded", "completed": return .green
    case "failed": return .red
    case "skipped": return .secondary
    case "running": return .blue
    case "cancelled": return .orange
    case "pending": return .secondary
    default: return .secondary
    }
}

private func teamStatusIcon(_ status: String) -> String {
    switch status {
    case "succeeded", "completed": return "checkmark.circle.fill"
    case "failed": return "xmark.octagon.fill"
    case "skipped": return "minus.circle.fill"
    case "running": return "arrow.triangle.2.circlepath"
    case "cancelled": return "slash.circle.fill"
    default: return "circle.dashed"
    }
}

public struct TeamStatusBadge: View {
    public let status: String

    public init(status: String) {
        self.status = status
    }

    public var body: some View {
        Label(status.isEmpty ? "pending" : status, systemImage: teamStatusIcon(status))
            .font(.caption2.weight(.semibold))
            .foregroundStyle(teamStatusColor(status))
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(teamStatusColor(status).opacity(0.14), in: Capsule())
    }
}

// MARK: - Pills

public struct MetricPill: View {
    public let icon: String
    public let text: String

    public init(icon: String, text: String) {
        self.icon = icon
        self.text = text
    }

    public var body: some View {
        Label(text, systemImage: icon)
            .font(.caption2.monospacedDigit())
            .foregroundStyle(.secondary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(.quaternary.opacity(0.5), in: Capsule())
    }
}

private func formatDuration(_ ms: UInt64) -> String {
    if ms < 1000 { return "\(ms)ms" }
    return String(format: "%.1fs", Double(ms) / 1000.0)
}

private func formatTokens(_ tokens: UInt64) -> String {
    tokens >= 1000 ? "\(tokens / 1000)k tok" : "\(tokens) tok"
}

// MARK: - Task card

/// One DAG node: role, status badge, dependency chips, and metric pills.
public struct TeamTaskCard: View {
    public let result: TeamTaskResult
    public let dependencies: [String]

    public init(result: TeamTaskResult, dependencies: [String] = []) {
        self.result = result
        self.dependencies = dependencies
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "person.crop.circle.fill")
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(result.taskId).font(.callout.weight(.semibold))
                    Text(result.role)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                TeamStatusBadge(status: result.status)
            }

            if !dependencies.isEmpty {
                HStack(spacing: 4) {
                    ForEach(dependencies, id: \.self) { dep in
                        Label(dep, systemImage: "arrow.triangle.branch")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(.quaternary.opacity(0.6), in: Capsule())
                    }
                }
            }

            HStack(spacing: 6) {
                MetricPill(icon: "number", text: formatTokens(result.tokensUsed))
                MetricPill(icon: "clock", text: formatDuration(result.durationMs))
            }

            if !result.summary.isEmpty {
                Text(result.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(4)
                    .textSelection(.enabled)
            }
            if let error = result.error, !error.isEmpty {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .lineLimit(4)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(teamStatusColor(result.status).opacity(0.3)))
    }
}

// MARK: - Message board

/// Shared timeline of `BoardMessage` entries posted during a team run.
public struct MessageBoardView: View {
    public let messages: [BoardMessage]

    public init(messages: [BoardMessage]) {
        self.messages = messages
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(messages) { message in
                MessageBoardRow(message: message)
                if message.id != messages.last?.id {
                    Divider().padding(.leading, 26)
                }
            }
        }
    }
}

private struct MessageBoardRow: View {
    let message: BoardMessage

    private var kindIcon: String {
        switch message.kind {
        case "directive": return "megaphone.fill"
        case "question": return "questionmark.bubble.fill"
        case "result": return "checkmark.seal.fill"
        case "status": return "info.circle.fill"
        default: return "bubble.left.fill"
        }
    }

    private var kindColor: Color {
        switch message.kind {
        case "directive": return .purple
        case "question": return .orange
        case "result": return .green
        case "status": return .blue
        default: return .secondary
        }
    }

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: kindIcon)
                .foregroundStyle(kindColor)
                .font(.callout)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(message.from).font(.caption.weight(.semibold))
                    if let to = message.to, !to.isEmpty {
                        Image(systemName: "arrow.right")
                            .font(.caption2)
                            .foregroundStyle(.tertiary)
                        Text(to).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                    } else {
                        Text("team").font(.caption).foregroundStyle(.tertiary)
                    }
                    Spacer(minLength: 0)
                    Text(message.kind)
                        .font(.caption2)
                        .foregroundStyle(kindColor)
                    Text(message.createdAt)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                }
                Text(message.body)
                    .font(.callout)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }
}

// MARK: - Teams view

/// Teams workspace: preset chooser, Run Team button, DAG task cards, and the
/// MessageBoard timeline for the latest run.
public struct TeamsView: View {
    @Environment(\.zenforge) private var client
    @State private var selectedPresetID: String = TeamPreset.researchCritiqueSynthesize.id
    @State private var isRunning = false
    @State private var errorMessage: String?
    @State private var selectedTeamID: String?

    public init() {}

    public var body: some View {
        Group {
            if let client {
                content(client)
            } else {
                ContentUnavailableView("Not Connected", systemImage: "person.3")
            }
        }
        .task {
            if let client, client.teams.isEmpty {
                do { _ = try await client.listTeams() } catch { errorMessage = error.localizedDescription }
            }
            if let client, client.computerStatus == nil {
                _ = try? await client.fetchComputerStatus()
            }
        }
    }

    private var preset: TeamPreset {
        TeamPreset.builtIns.first { $0.id == selectedPresetID } ?? TeamPreset.researchCritiqueSynthesize
    }

    @ViewBuilder
    private func content(_ client: ZenForgeClient) -> some View {
        List {
            Section("Team") {
                Picker("Preset", selection: $selectedPresetID) {
                    ForEach(TeamPreset.builtIns) { preset in
                        Text(preset.name).tag(preset.id)
                    }
                }
                .pickerStyle(.menu)

                HStack {
                    Button {
                        Task { await runTeam(client) }
                    } label: {
                        HStack(spacing: 6) {
                            if isRunning { ProgressView().controlSize(.small) }
                            Label(isRunning ? "Running…" : "Run Team", systemImage: "play.fill")
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(isRunning || !client.wsConnected)
                    Spacer()
                    Text("\(preset.tasks.count) tasks")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                if let errorMessage {
                    Label(errorMessage, systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }

            Section("DAG") {
                ForEach(preset.tasks) { task in
                    let result = selectedRun(client)?.results.first { $0.taskId == task.id }
                    TeamTaskCard(
                        result: result ?? TeamTaskResult(
                            taskId: task.id,
                            role: task.role,
                            status: result == nil ? "pending" : result!.status
                        ),
                        dependencies: task.dependsOn
                    )
                    .listRowSeparator(.hidden)
                }
            }

            if let run = selectedRun(client), !run.boardMessages.isEmpty {
                Section("Message Board") {
                    MessageBoardView(messages: run.boardMessages)
                }
            }

            if let run = selectedRun(client), let error = run.error, !error.isEmpty {
                Section("Error") {
                    Text(error).font(.caption).foregroundStyle(.red)
                }
            }

            if !client.teams.isEmpty {
                Section("Recent Runs") {
                    ForEach(client.teams) { team in
                        Button {
                            selectedTeamID = team.teamId
                        } label: {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(team.teamId).font(.callout.weight(.medium))
                                    Text(team.createdAt).font(.caption2).foregroundStyle(.tertiary)
                                }
                                Spacer()
                                TeamStatusBadge(status: team.status)
                                MetricPill(icon: "number", text: formatTokens(team.totalTokens))
                            }
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        }
        .listStyle(.inset)
        .navigationTitle("Teams")
    }

    private func selectedRun(_ client: ZenForgeClient) -> TeamRunRecord? {
        if let selectedTeamID, let match = client.teams.first(where: { $0.teamId == selectedTeamID }) {
            return match
        }
        return client.teams.first
    }

    private func runTeam(_ client: ZenForgeClient) async {
        isRunning = true
        errorMessage = nil
        defer { isRunning = false }
        do {
            let record = try await client.runTeam(tasks: preset.tasks)
            selectedTeamID = record.teamId
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
