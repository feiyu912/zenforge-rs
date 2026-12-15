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
    case "succeeded", "completed": return InspectorPalette.success
    case "failed": return InspectorPalette.danger
    case "skipped": return InspectorPalette.muted
    case "running": return InspectorPalette.accentBlue
    case "cancelled": return InspectorPalette.warn
    case "pending": return InspectorPalette.muted
    default: return InspectorPalette.muted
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
            .font(.system(size: 10.5).monospacedDigit())
            .foregroundStyle(InspectorPalette.secondary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(InspectorPalette.surfaceHover, in: Capsule())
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
                    .font(.system(size: 13))
                    .foregroundStyle(InspectorPalette.muted)
                VStack(alignment: .leading, spacing: 1) {
                    Text(result.taskId)
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(InspectorPalette.primary)
                    Text(result.role)
                        .font(.system(size: 11))
                        .foregroundStyle(InspectorPalette.secondary)
                }
                Spacer(minLength: 0)
                TeamStatusBadge(status: result.status)
            }

            if !dependencies.isEmpty {
                HStack(spacing: 4) {
                    ForEach(dependencies, id: \.self) { dep in
                        Label(dep, systemImage: "arrow.triangle.branch")
                            .font(.system(size: 10.5))
                            .foregroundStyle(InspectorPalette.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(InspectorPalette.surfaceHover, in: Capsule())
                    }
                }
            }

            HStack(spacing: 6) {
                MetricPill(icon: "number", text: formatTokens(result.tokensUsed))
                MetricPill(icon: "clock", text: formatDuration(result.durationMs))
            }

            if !result.summary.isEmpty {
                Text(result.summary)
                    .font(.system(size: 11.5))
                    .foregroundStyle(InspectorPalette.secondary)
                    .lineLimit(4)
                    .textSelection(.enabled)
            }
            if let error = result.error, !error.isEmpty {
                Text(error)
                    .font(.system(size: 11.5))
                    .foregroundStyle(InspectorPalette.danger)
                    .lineLimit(4)
            }
        }
        .padding(11)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(InspectorPalette.surface, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(InspectorPalette.border))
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
        case "directive": return Color(red: 0.75, green: 0.60, blue: 0.95)
        case "question": return InspectorPalette.warn
        case "result": return InspectorPalette.success
        case "status": return InspectorPalette.accentBlue
        default: return InspectorPalette.muted
        }
    }

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: kindIcon)
                .foregroundStyle(kindColor)
                .font(.system(size: 12))
                .frame(width: 16)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(message.from)
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(InspectorPalette.primary)
                    if let to = message.to, !to.isEmpty {
                        Image(systemName: "arrow.right")
                            .font(.system(size: 9))
                            .foregroundStyle(InspectorPalette.muted)
                        Text(to)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(InspectorPalette.secondary)
                    } else {
                        Text("team")
                            .font(.system(size: 11))
                            .foregroundStyle(InspectorPalette.muted)
                    }
                    Spacer(minLength: 0)
                    Text(message.kind)
                        .font(.system(size: 10.5))
                        .foregroundStyle(kindColor)
                    Text(message.createdAt)
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(InspectorPalette.muted)
                        .lineLimit(1)
                }
                Text(message.body)
                    .font(.system(size: 12))
                    .foregroundStyle(InspectorPalette.primary)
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
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                inspectorSection("Team") {
                    Picker("Preset", selection: $selectedPresetID) {
                        ForEach(TeamPreset.builtIns) { preset in
                            Text(preset.name).tag(preset.id)
                        }
                    }
                    .pickerStyle(.menu)
                    .labelsHidden()

                    HStack(spacing: 8) {
                        Button {
                            Task { await runTeam(client) }
                        } label: {
                            HStack(spacing: 6) {
                                if isRunning { ProgressView().controlSize(.mini) }
                                Label(isRunning ? "Running…" : "Run Team", systemImage: "play.fill")
                            }
                        }
                        .buttonStyle(InspectorPrimaryButton())
                        .disabled(isRunning || !client.wsConnected)
                        Spacer(minLength: 0)
                        Text("\(preset.tasks.count) tasks")
                            .font(.system(size: 11))
                            .foregroundStyle(InspectorPalette.muted)
                    }

                    if let errorMessage {
                        Label(errorMessage, systemImage: "exclamationmark.triangle")
                            .font(.system(size: 11.5))
                            .foregroundStyle(Color(red: 1, green: 0.27, blue: 0.23))
                    }
                }

                inspectorSection("DAG") {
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
                    }
                }

                if let run = selectedRun(client), !run.boardMessages.isEmpty {
                    inspectorSection("Message Board") {
                        MessageBoardView(messages: run.boardMessages)
                    }
                }

                if let run = selectedRun(client), let error = run.error, !error.isEmpty {
                    inspectorSection("Error") {
                        Text(error)
                            .font(.system(size: 11.5))
                            .foregroundStyle(Color(red: 1, green: 0.27, blue: 0.23))
                    }
                }

                if !client.teams.isEmpty {
                    inspectorSection("Recent Runs") {
                        ForEach(client.teams) { team in
                            Button {
                                selectedTeamID = team.teamId
                            } label: {
                                HStack(spacing: 8) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(team.teamId)
                                            .font(.system(size: 12.5, weight: .medium))
                                            .foregroundStyle(InspectorPalette.primary)
                                        Text(team.createdAt)
                                            .font(.system(size: 10.5))
                                            .foregroundStyle(InspectorPalette.muted)
                                    }
                                    Spacer(minLength: 0)
                                    TeamStatusBadge(status: team.status)
                                    MetricPill(icon: "number", text: formatTokens(team.totalTokens))
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 8)
                                .background(InspectorPalette.surface, in: RoundedRectangle(cornerRadius: 8))
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
            .padding(12)
        }
    }

    @ViewBuilder
    private func inspectorSection<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.system(size: 11, weight: .semibold))
                .textCase(.uppercase)
                .foregroundStyle(InspectorPalette.muted)
            content()
        }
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
