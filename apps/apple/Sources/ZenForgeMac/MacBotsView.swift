import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacBotsView: View {
    @Environment(ThemeManager.self) private var themeManager
    let client: ZenForgeClient
    @Binding var showCreateBot: Bool

    @State private var selectedBot: BotDefinition?
    @State private var editingBot: BotDefinition?
    @State private var memoriesBot: BotDefinition?
    @State private var errorMessage: String?

    var body: some View {
        let p = themeManager.palette
        return ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                header

                if client.bots.isEmpty {
                    emptyState
                } else {
                    VStack(spacing: 10) {
                        ForEach(client.bots) { bot in
                            BotRow(
                                bot: bot,
                                client: client,
                                onActivity: { selectedBot = bot },
                                onEdit: { editingBot = bot },
                                onMemories: { memoriesBot = bot }
                            )
                        }
                    }
                }
            }
            .padding(.horizontal, 32)
            .padding(.vertical, 24)
            .frame(maxWidth: 900, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .background(p.canvas)
        .sheet(item: $selectedBot) { bot in
            BotActivitySheet(bot: bot, client: client)
                .environment(\.zenforge, client)
                .environment(themeManager)
        }
        .sheet(item: $editingBot) { bot in
            EditBotSheet(bot: bot, client: client)
                .environment(\.zenforge, client)
                .environment(themeManager)
        }
        .sheet(item: $memoriesBot) { bot in
            BotMemoriesSheet(bot: bot, client: client)
                .environment(\.zenforge, client)
                .environment(themeManager)
        }
        .task {
            if client.bots.isEmpty {
                do { _ = try await client.listBots() } catch {
                    errorMessage = error.localizedDescription
                }
            }
        }
    }

    private var header: some View {
        let p = themeManager.palette
        return HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Automations")
                    .font(.system(size: 22, weight: .semibold))
                    .foregroundStyle(p.textPrimary)
                Text("Bots run prompts on a schedule or on demand.")
                    .font(.system(size: 13))
                    .foregroundStyle(p.textSecondary)
            }
            Spacer(minLength: 0)
            Button {
                showCreateBot = true
            } label: {
                Label("New Bot", systemImage: "plus")
            }
            .buttonStyle(ThemePrimaryButton())
            .pointingHandCursor()
        }
    }

    @ViewBuilder
    private var emptyState: some View {
        let p = themeManager.palette
        VStack(spacing: 10) {
            Image(systemName: "cpu")
                .font(.system(size: 22))
                .foregroundStyle(p.textMuted)
            Text("No Bots Yet")
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(p.textSecondary)
            Button("Create Bot") { showCreateBot = true }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 60)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 12))
        .hairline(p.border, radius: 12)

        if let errorMessage {
            Text(errorMessage)
                .font(.system(size: 12))
                .foregroundStyle(Color(hex: 0xFF453A))
        }
    }
}

private struct BotRow: View {
    @Environment(ThemeManager.self) private var themeManager
    let bot: BotDefinition
    let client: ZenForgeClient
    let onActivity: () -> Void
    let onEdit: () -> Void
    let onMemories: () -> Void

    @State private var busy = false

    var body: some View {
        let p = themeManager.palette
        return HStack(spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text(bot.name)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(p.textPrimary)
                if !bot.description.isEmpty {
                    Text(bot.description)
                        .font(.system(size: 12))
                        .foregroundStyle(p.textSecondary)
                        .lineLimit(1)
                }
                if let spec = bot.scheduleSpec, !spec.isEmpty {
                    HStack(spacing: 4) {
                        Image(systemName: "clock")
                            .font(.system(size: 10))
                        Text(spec)
                            .font(.system(size: 11.5, design: .monospaced))
                    }
                    .foregroundStyle(p.textMuted)
                }
            }
            Spacer(minLength: 0)

            Toggle("", isOn: Binding(
                get: { bot.enabled },
                set: { enabled in
                    Task {
                        busy = true
                        _ = try? await client.toggleBot(id: bot.id, enabled: enabled)
                        busy = false
                    }
                }
            ))
            .labelsHidden()
            .toggleStyle(.switch)
            .tint(p.accentBlue)
            .disabled(busy)

            Button("Run Now") {
                Task {
                    busy = true
                    _ = try? await client.triggerBot(id: bot.id)
                    _ = try? await client.listRuns()
                    busy = false
                }
            }
            .buttonStyle(ThemeSecondaryButton())
            .disabled(busy)

            Button("Edit", action: onEdit)
                .buttonStyle(ThemeSecondaryButton())

            Button("Memories", action: onMemories)
                .buttonStyle(ThemeSecondaryButton())

            Button("Activity", action: onActivity)
                .buttonStyle(ThemeSecondaryButton())
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 12))
        .hairline(p.border, radius: 12)
    }
}

struct CreateBotSheet: View {
    @Environment(\.zenforge) private var client
    @Environment(\.dismiss) private var dismiss
    @Environment(ThemeManager.self) private var themeManager

    @State private var name = ""
    @State private var description = ""
    @State private var instructions = ""
    @State private var scheduleSpec = ""
    @State private var timezone = "UTC"
    @State private var errorMessage: String?

    private var canSubmit: Bool { !name.trimmingCharacters(in: .whitespaces).isEmpty }

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 16) {
            Text("Create Bot")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(p.textPrimary)

            VStack(alignment: .leading, spacing: 10) {
                field("Name", text: $name)
                field("Description", text: $description)
                field("Schedule (cron, optional)", text: $scheduleSpec)
                field("Timezone", text: $timezone)
                VStack(alignment: .leading, spacing: 6) {
                    Text("Instructions")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(p.textMuted)
                    TextEditor(text: $instructions)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(p.textPrimary)
                        .scrollContentBackground(.hidden)
                        .frame(minHeight: 120)
                        .padding(8)
                        .background(p.codeBg, in: RoundedRectangle(cornerRadius: 8))
                        .hairline(p.border, radius: 8)
                        .iBeamCursor()
                }
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 12))
                    .foregroundStyle(Color(hex: 0xFF453A))
            }

            HStack(spacing: 8) {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .keyboardShortcut(.cancelAction)
                Button("Create") { Task { await create() } }
                    .buttonStyle(ThemePrimaryButton())
                    .pointingHandCursor()
                    .disabled(!canSubmit)
            }
        }
        .padding(20)
        .frame(width: 480)
        .background(p.sidebar)
        .preferredColorScheme(themeManager.theme.colorScheme)
    }

    private func field(_ placeholder: String, text: Binding<String>) -> some View {
        let p = themeManager.palette
        return TextField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .foregroundStyle(p.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(p.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(p.border, radius: 8)
    }

    private func create() async {
        guard let client else { return }
        let request = CreateBotRequest(
            name: name.trimmingCharacters(in: .whitespaces),
            description: description,
            instructions: instructions,
            scheduleSpec: scheduleSpec.isEmpty ? nil : scheduleSpec,
            timezone: timezone.isEmpty ? nil : timezone
        )
        do {
            _ = try await client.createBot(request)
            dismiss()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

private struct BotActivitySheet: View {
    @Environment(ThemeManager.self) private var themeManager
    let bot: BotDefinition
    let client: ZenForgeClient
    @Environment(\.dismiss) private var dismiss

    @State private var activity: [BotActivity] = []
    @State private var errorMessage: String?

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(bot.name)
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundStyle(p.textPrimary)
                    Text("Activity")
                        .font(.system(size: 12))
                        .foregroundStyle(p.textMuted)
                }
                Spacer()
                Button("Done") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .keyboardShortcut(.defaultAction)
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(Color(hex: 0xFF453A))
                    .font(.system(size: 12))
            }

            if activity.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "clock")
                        .font(.system(size: 20))
                        .foregroundStyle(p.textMuted)
                    Text("No Activity")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(p.textSecondary)
                    Text("Runs triggered by this bot will appear here.")
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.textMuted)
                }
                .frame(maxWidth: .infinity, minHeight: 220)
            } else {
                ScrollView {
                    VStack(spacing: 8) {
                        ForEach(activity) { entry in
                            HStack(alignment: .top) {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(entry.trigger)
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(p.textPrimary)
                                    if let summary = entry.summary {
                                        Text(summary)
                                            .font(.system(size: 12))
                                            .foregroundStyle(p.textSecondary)
                                            .lineLimit(2)
                                    }
                                    if let error = entry.error {
                                        Text(error)
                                            .font(.system(size: 12))
                                            .foregroundStyle(Color(hex: 0xFF453A))
                                            .lineLimit(2)
                                    }
                                }
                                Spacer()
                                VStack(alignment: .trailing, spacing: 3) {
                                    Text(entry.status)
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(p.textSecondary)
                                    Text(entry.startedAt)
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(p.textMuted)
                                }
                            }
                            .padding(10)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 10))
                            .hairline(p.border, radius: 10)
                        }
                    }
                }
            }
        }
        .padding(20)
        .frame(width: 520, height: 460)
        .background(p.sidebar)
        .preferredColorScheme(themeManager.theme.colorScheme)
        .task {
            do { activity = try await client.botActivity(id: bot.id) } catch {
                errorMessage = error.localizedDescription
            }
        }
    }
}

// MARK: - Edit Bot

private struct EditBotSheet: View {
    @Environment(ThemeManager.self) private var themeManager
    let bot: BotDefinition
    let client: ZenForgeClient
    @Environment(\.dismiss) private var dismiss

    @State private var name: String
    @State private var description: String
    @State private var instructions: String
    @State private var scheduleSpec: String
    @State private var allowOverlap: Bool
    @State private var errorMessage: String?
    @State private var saving = false

    init(bot: BotDefinition, client: ZenForgeClient) {
        self.bot = bot
        self.client = client
        _name = State(initialValue: bot.name)
        _description = State(initialValue: bot.description)
        _instructions = State(initialValue: bot.instructions)
        _scheduleSpec = State(initialValue: bot.scheduleSpec ?? "")
        _allowOverlap = State(initialValue: bot.allowOverlap)
    }

    private var canSave: Bool {
        !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 16) {
            Text("Edit Bot")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(p.textPrimary)

            VStack(alignment: .leading, spacing: 10) {
                field("Name", text: $name)
                field("Description", text: $description)
                field("Schedule (cron, optional)", text: $scheduleSpec)
                Toggle(isOn: $allowOverlap) {
                    Text("Allow overlapping runs")
                        .font(.system(size: 12.5))
                        .foregroundStyle(p.textPrimary)
                }
                .toggleStyle(.switch)
                .tint(p.accentBlue)
                VStack(alignment: .leading, spacing: 6) {
                    Text("Instructions")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(p.textMuted)
                    TextEditor(text: $instructions)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(p.textPrimary)
                        .scrollContentBackground(.hidden)
                        .frame(minHeight: 120)
                        .padding(8)
                        .background(p.codeBg, in: RoundedRectangle(cornerRadius: 8))
                        .hairline(p.border, radius: 8)
                        .iBeamCursor()
                }
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 12))
                    .foregroundStyle(Color(hex: 0xFF453A))
            }

            HStack(spacing: 8) {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .keyboardShortcut(.cancelAction)
                Button(saving ? "Saving…" : "Save") { Task { await save() } }
                    .buttonStyle(ThemePrimaryButton())
                    .pointingHandCursor()
                    .disabled(!canSave || saving)
            }
        }
        .padding(20)
        .frame(width: 480)
        .background(p.sidebar)
        .preferredColorScheme(themeManager.theme.colorScheme)
    }

    private func field(_ placeholder: String, text: Binding<String>) -> some View {
        let p = themeManager.palette
        return TextField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .foregroundStyle(p.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(p.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(p.border, radius: 8)
    }

    private func save() async {
        errorMessage = nil
        saving = true
        defer { saving = false }
        do {
            let trimmedSpec = scheduleSpec.trimmingCharacters(in: .whitespacesAndNewlines)
            _ = try await client.updateBot(
                id: bot.id,
                name: name.trimmingCharacters(in: .whitespacesAndNewlines),
                description: description.trimmingCharacters(in: .whitespacesAndNewlines),
                instructions: instructions,
                scheduleSpec: trimmedSpec.isEmpty ? "" : trimmedSpec,
                allowOverlap: allowOverlap
            )
            dismiss()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

// MARK: - Bot Memories

private struct BotMemoriesSheet: View {
    @Environment(ThemeManager.self) private var themeManager
    let bot: BotDefinition
    let client: ZenForgeClient
    @Environment(\.dismiss) private var dismiss

    @State private var memories: [MemoryEntry] = []
    @State private var errorMessage: String?
    @State private var loading = true

    private var namespace: String {
        bot.memoryNamespace.isEmpty ? bot.id : bot.memoryNamespace
    }

    var body: some View {
        let p = themeManager.palette
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(bot.name)
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundStyle(p.textPrimary)
                    Text("Memories · \(namespace)")
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(p.textMuted)
                }
                Spacer()
                Button {
                    Task { await load() }
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .buttonStyle(ThemeSecondaryButton())
                Button("Done") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .keyboardShortcut(.defaultAction)
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 12))
                    .foregroundStyle(Color(hex: 0xFF453A))
            }

            if loading && memories.isEmpty {
                ProgressView()
                    .controlSize(.small)
                    .frame(maxWidth: .infinity, minHeight: 180)
            } else if memories.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "brain")
                        .font(.system(size: 20))
                        .foregroundStyle(p.textMuted)
                    Text("No Memories")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(p.textSecondary)
                    Text("Learnings this bot stores for its namespace will appear here.")
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.textMuted)
                        .multilineTextAlignment(.center)
                }
                .frame(maxWidth: .infinity, minHeight: 220)
            } else {
                ScrollView {
                    VStack(spacing: 8) {
                        ForEach(memories) { entry in
                            VStack(alignment: .leading, spacing: 6) {
                                Text(entry.text)
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(p.textPrimary)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .textSelection(.enabled)
                                HStack(spacing: 6) {
                                    if !entry.scope.isEmpty {
                                        badge(entry.scope)
                                    }
                                    if let project = entry.project, !project.isEmpty {
                                        badge(project)
                                    }
                                    ForEach(entry.tags, id: \.self) { tag in
                                        badge("#\(tag)")
                                    }
                                    Spacer(minLength: 0)
                                    if !entry.createdAt.isEmpty {
                                        Text(entry.createdAt)
                                            .font(.system(size: 10.5))
                                            .foregroundStyle(p.textMuted)
                                            .lineLimit(1)
                                    }
                                }
                            }
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(p.surface, in: RoundedRectangle(cornerRadius: 10))
                            .hairline(p.border, radius: 10)
                        }
                    }
                }
            }
        }
        .padding(20)
        .frame(width: 540, height: 480)
        .background(p.sidebar)
        .preferredColorScheme(themeManager.theme.colorScheme)
        .task { await load() }
    }

    private func badge(_ text: String) -> some View {
        let p = themeManager.palette
        return Text(text)
            .font(.system(size: 10.5))
            .foregroundStyle(p.textSecondary)
            .padding(.horizontal, 6)
            .frame(height: 18)
            .background(p.surfaceHover, in: RoundedRectangle(cornerRadius: 5))
    }

    private func load() async {
        loading = true
        errorMessage = nil
        defer { loading = false }
        do {
            memories = try await client.listBotMemories(namespace: namespace)
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

