import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacBotsView: View {
    let client: ZenForgeClient
    @Binding var showCreateBot: Bool

    @State private var selectedBot: BotDefinition?
    @State private var errorMessage: String?

    var body: some View {
        Group {
            if client.bots.isEmpty {
                ContentUnavailableView {
                    Label("No Bots Yet", systemImage: "cpu")
                } description: {
                    Text("Bots run prompts on a schedule or on demand.")
                } actions: {
                    Button("Create Bot") { showCreateBot = true }
                        .buttonStyle(.borderedProminent)
                }
            } else {
                List(selection: $selectedBot) {
                    ForEach(client.bots) { bot in
                        BotRow(bot: bot, client: client, onActivity: { selectedBot = bot })
                            .tag(bot)
                    }
                }
            }
        }
        .navigationTitle("Bots")
        .toolbar {
            ToolbarItem {
                Button {
                    showCreateBot = true
                } label: {
                    Label("New Bot", systemImage: "plus")
                }
            }
            if let errorMessage {
                ToolbarItem {
                    Label(errorMessage, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                        .font(.caption)
                }
            }
        }
        .sheet(item: $selectedBot) { bot in
            BotActivitySheet(bot: bot, client: client)
                .environment(\.zenforge, client)
        }
        .task {
            if client.bots.isEmpty {
                do { _ = try await client.listBots() } catch {
                    errorMessage = error.localizedDescription
                }
            }
        }
    }
}

private struct BotRow: View {
    let bot: BotDefinition
    let client: ZenForgeClient
    let onActivity: () -> Void

    @State private var busy = false

    var body: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                Text(bot.name).font(.headline)
                if !bot.description.isEmpty {
                    Text(bot.description)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                if let spec = bot.scheduleSpec, !spec.isEmpty {
                    Label(spec, systemImage: "clock")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                }
            }
            Spacer()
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
            .disabled(busy)

            Button("Run Now") {
                Task {
                    busy = true
                    _ = try? await client.triggerBot(id: bot.id)
                    _ = try? await client.listRuns()
                    busy = false
                }
            }
            .disabled(busy)

            Button("Activity", action: onActivity)
        }
        .padding(.vertical, 4)
    }
}

struct CreateBotSheet: View {
    @Environment(\.zenforge) private var client
    @Environment(\.dismiss) private var dismiss

    @State private var name = ""
    @State private var description = ""
    @State private var instructions = ""
    @State private var scheduleSpec = ""
    @State private var timezone = "UTC"
    @State private var errorMessage: String?

    private var canSubmit: Bool { !name.trimmingCharacters(in: .whitespaces).isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Create Bot").font(.title2.bold())
            Form {
                TextField("Name", text: $name)
                TextField("Description", text: $description)
                TextField("Schedule (cron, optional)", text: $scheduleSpec)
                TextField("Timezone", text: $timezone)
                Section("Instructions") {
                    TextEditor(text: $instructions)
                        .frame(minHeight: 120)
                        .font(.body.monospaced())
                }
            }
            .formStyle(.grouped)

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Create") { Task { await create() } }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canSubmit)
            }
        }
        .padding(20)
        .frame(width: 480)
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
    let bot: BotDefinition
    let client: ZenForgeClient
    @Environment(\.dismiss) private var dismiss

    @State private var activity: [BotActivity] = []
    @State private var errorMessage: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading) {
                    Text(bot.name).font(.title2.bold())
                    Text("Activity").font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Done") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.red)
                    .font(.caption)
            }

            if activity.isEmpty {
                ContentUnavailableView("No Activity", systemImage: "clock", description: Text("Runs triggered by this bot will appear here."))
                    .frame(minHeight: 220)
            } else {
                List(activity) { entry in
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(entry.trigger).font(.callout.weight(.semibold))
                            if let summary = entry.summary {
                                Text(summary).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                            }
                            if let error = entry.error {
                                Text(error).font(.caption).foregroundStyle(.red).lineLimit(2)
                            }
                        }
                        Spacer()
                        VStack(alignment: .trailing, spacing: 3) {
                            Text(entry.status).font(.caption.weight(.medium))
                            Text(entry.startedAt).font(.caption2).foregroundStyle(.tertiary)
                        }
                    }
                }
            }
        }
        .padding(20)
        .frame(width: 520, height: 460)
        .task {
            do { activity = try await client.botActivity(id: bot.id) } catch {
                errorMessage = error.localizedDescription
            }
        }
    }
}
