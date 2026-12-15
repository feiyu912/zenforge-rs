import SwiftUI
import ZenForgeKit

/// Two-tab Extensions hub: installed agent Skills and stdio MCP servers.
/// Embedded by MacSettingsView's Extensions destination.
struct MacExtensionsView: View {
    let client: ZenForgeClient

    enum HubTab: String, CaseIterable, Identifiable {
        case skills, mcp
        var id: String { rawValue }
        var title: String { self == .skills ? "Skills" : "MCP Servers" }
    }

    @Environment(ThemeManager.self) private var themeManager

    @State private var tab: HubTab = .skills
    @State private var search = ""
    @State private var showInstallSkill = false
    @State private var showCustomMcp = false
    @State private var mcpName = ""
    @State private var mcpCommand = ""
    @State private var mcpArgs = ""
    @State private var busySkill: String?
    @State private var busyServer: String?
    @State private var busyPreset: String?
    @State private var status: String?
    @State private var errorMessage: String?

    private let presets = McpPreset.builtIns
    private var palette: Theme.Palette { themeManager.palette }

    private var query: String { search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }

    private var filteredSkills: [SkillItem] {
        guard !query.isEmpty else { return client.skills }
        return client.skills.filter {
            $0.name.lowercased().contains(query)
                || $0.description.lowercased().contains(query)
                || $0.source.lowercased().contains(query)
        }
    }

    private var filteredServers: [McpServerItem] {
        guard !query.isEmpty else { return client.mcpServers }
        return client.mcpServers.filter {
            $0.name.lowercased().contains(query)
                || $0.command.lowercased().contains(query)
                || $0.args.joined(separator: " ").lowercased().contains(query)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            if let errorMessage {
                banner(errorMessage, icon: "exclamationmark.triangle", tint: Color(hex: 0xFF453A))
            } else if let status {
                banner(status, icon: "checkmark.circle", tint: Color(hex: 0x34C759))
            }
            switch tab {
            case .skills: skillsTab
            case .mcp: mcpTab
            }
        }
        .sheet(isPresented: $showInstallSkill) {
            InstallSkillSheet(client: client) { status = "Installed \($0)" }
                .environment(themeManager)
        }
        .task {
            if client.skills.isEmpty { _ = try? await client.listSkills() }
            if client.mcpServers.isEmpty { _ = try? await client.listMcpServers() }
        }
    }

    // MARK: - Chrome

    private var header: some View {
        HStack(spacing: 10) {
            HStack(spacing: 2) {
                ForEach(HubTab.allCases) { item in
                    let active = tab == item
                    Button {
                        withAnimation(.easeOut(duration: 0.15)) { tab = item }
                    } label: {
                        Text(item.title)
                            .font(.system(size: 12.5, weight: active ? .semibold : .regular))
                            .foregroundStyle(active ? palette.textPrimary : palette.textSecondary)
                            .padding(.horizontal, 10)
                            .frame(height: 28)
                            .background(active ? palette.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .pointingHandCursor()
                }
            }
            .padding(3)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 9))
            .hairline(palette.border, radius: 9)

            Spacer(minLength: 0)

            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.textMuted)
                TextField(tab == .skills ? "Search skills…" : "Search servers…", text: $search)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12.5))
                    .foregroundStyle(palette.textPrimary)
            }
            .padding(.horizontal, 10)
            .frame(width: 210, height: 28)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(palette.border, radius: 8)
        }
    }

    private func banner(_ text: String, icon: String, tint: Color) -> some View {
        HStack(spacing: 6) {
            Image(systemName: icon).font(.system(size: 11.5))
            Text(text).font(.system(size: 11.5)).lineLimit(2)
            Spacer(minLength: 0)
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
        .hairline(tint.opacity(0.25), radius: 8)
    }

    private func sectionTitle(_ title: String, trailing: AnyView? = nil) -> some View {
        HStack {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .textCase(.uppercase)
                .foregroundStyle(palette.textMuted)
                .tracking(0.4)
            Spacer(minLength: 0)
            if let trailing { trailing }
        }
    }

    // MARK: - Skills

    private var skillsTab: some View {
        VStack(alignment: .leading, spacing: 12) {
            sectionTitle("Skills", trailing: AnyView(
                Button {
                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { showInstallSkill = true }
                } label: {
                    Label("Install Skill", systemImage: "plus")
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
            ))

            if filteredSkills.isEmpty {
                emptyState(
                    icon: "book.closed",
                    title: client.skills.isEmpty ? "No Skills Installed" : "No Matching Skills",
                    detail: client.skills.isEmpty
                        ? "Install a skill from a Git URL or create a SKILL.md."
                        : "Try a different search."
                )
            } else {
                VStack(spacing: 6) { ForEach(filteredSkills) { skillRow($0) } }
            }
        }
    }

    private func skillRow(_ skill: SkillItem) -> some View {
        let busy = busySkill == skill.name
        let removable = skill.source.lowercased() != "bundled"
        return HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(skill.name)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                    sourcePill(skill.source)
                }
                if !skill.description.isEmpty {
                    Text(skill.description)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)
                        .lineLimit(2)
                }
            }
            Spacer(minLength: 0)
            if removable {
                if busy {
                    ProgressView().controlSize(.small)
                } else {
                    Button("Delete") { Task { await deleteSkill(skill) } }
                        .buttonStyle(ThemeSecondaryButton())
                        .pointingHandCursor()
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 9)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 9))
        .hairline(palette.border, radius: 9)
    }

    private func sourcePill(_ source: String) -> some View {
        let isUser = source.lowercased() != "bundled"
        return Text(source.uppercased())
            .font(.system(size: 9.5, weight: .semibold))
            .foregroundStyle(isUser ? palette.accentBlue : palette.textSecondary)
            .padding(.horizontal, 6)
            .frame(height: 17)
            .background((isUser ? palette.accentBlue : palette.textMuted).opacity(0.14), in: RoundedRectangle(cornerRadius: 5))
    }

    // MARK: - MCP

    private var mcpTab: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 8) {
                sectionTitle("Presets")
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 190), spacing: 8)], spacing: 8) {
                    ForEach(presets) { presetCard($0) }
                }
            }

            VStack(alignment: .leading, spacing: 8) {
                sectionTitle("Servers", trailing: AnyView(
                    Button {
                        withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { showCustomMcp.toggle() }
                    } label: {
                        Label(showCustomMcp ? "Close" : "Custom Server", systemImage: showCustomMcp ? "xmark" : "plus")
                    }
                    .buttonStyle(ThemeSecondaryButton())
                    .pointingHandCursor()
                ))

                if showCustomMcp { customServerForm }

                if filteredServers.isEmpty {
                    emptyState(
                        icon: "puzzlepiece.extension",
                        title: client.mcpServers.isEmpty ? "No MCP Servers" : "No Matching Servers",
                        detail: client.mcpServers.isEmpty
                            ? "Add a preset above or register a custom stdio server."
                            : "Try a different search."
                    )
                } else {
                    VStack(spacing: 6) { ForEach(filteredServers) { serverRow($0) } }
                }
            }
        }
    }

    private func presetCard(_ preset: McpPreset) -> some View {
        let installed = client.mcpServers.contains { $0.name.caseInsensitiveCompare(preset.name) == .orderedSame }
        let busy = busyPreset == preset.name
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(preset.name)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                    .lineLimit(1)
                Spacer(minLength: 0)
                if installed {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(Color(hex: 0x34C759))
                } else if busy {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "plus.circle.fill")
                        .font(.system(size: 14))
                        .foregroundStyle(palette.accentBlue)
                }
            }
            Text(preset.summary)
                .font(.system(size: 11))
                .foregroundStyle(palette.textSecondary)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 9))
        .hairline(palette.border, radius: 9)
        .contentShape(Rectangle())
        .pointingHandCursor()
        .onTapGesture {
            guard !installed, !busy else { return }
            Task { await addPreset(preset) }
        }
        .opacity(installed ? 0.75 : 1)
    }

    private func serverRow(_ server: McpServerItem) -> some View {
        let busy = busyServer == server.id
        let invocation = ([server.command] + server.args).joined(separator: " ")
        return HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(server.name)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                    .lineLimit(1)
                Text(invocation)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(palette.textMuted)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
            if busy {
                ProgressView().controlSize(.small)
            } else {
                Button("Delete") { Task { await deleteServer(server) } }
                    .buttonStyle(ThemeSecondaryButton())
                    .pointingHandCursor()
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 46)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 9))
        .hairline(palette.border, radius: 9)
    }

    private var customServerForm: some View {
        VStack(alignment: .leading, spacing: 8) {
            hubField("Name (e.g. github)", text: $mcpName)
            hubField("Command (e.g. npx / uvx)", text: $mcpCommand)
            hubField("Arguments (space-separated)", text: $mcpArgs)
            HStack(spacing: 8) {
                Text("Runs as a local stdio MCP server.")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.textMuted)
                Spacer(minLength: 0)
                Button("Add Server") { Task { await addCustomServer() } }
                    .buttonStyle(ThemePrimaryButton())
                    .pointingHandCursor()
                    .disabled(mcpName.trimmingCharacters(in: .whitespaces).isEmpty
                        || mcpCommand.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(12)
        .background(palette.surface.opacity(0.6), in: RoundedRectangle(cornerRadius: 9))
        .hairline(palette.border, radius: 9)
    }

    private func hubField(_ placeholder: String, text: Binding<String>) -> some View {
        TextField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 12.5))
            .foregroundStyle(palette.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 30)
            .background(palette.codeBg, in: RoundedRectangle(cornerRadius: 7))
            .hairline(palette.border, radius: 7)
    }

    private func emptyState(icon: String, title: String, detail: String) -> some View {
        VStack(spacing: 8) {
            Image(systemName: icon)
                .font(.system(size: 20))
                .foregroundStyle(palette.textMuted)
            Text(title)
                .font(.system(size: 13.5, weight: .medium))
                .foregroundStyle(palette.textSecondary)
            Text(detail)
                .font(.system(size: 11.5))
                .foregroundStyle(palette.textMuted)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 30)
        .padding(.horizontal, 16)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 10))
        .hairline(palette.border, radius: 10)
    }

    // MARK: - Actions

    private func deleteSkill(_ skill: SkillItem) async {
        errorMessage = nil
        busySkill = skill.name
        defer { busySkill = nil }
        do {
            try await client.deleteSkill(name: skill.name)
            status = "Deleted \(skill.name)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func addPreset(_ preset: McpPreset) async {
        errorMessage = nil
        busyPreset = preset.name
        defer { busyPreset = nil }
        do {
            _ = try await client.addMcpServer(name: preset.name, command: preset.command, args: preset.args)
            status = "Added \(preset.name)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func addCustomServer() async {
        errorMessage = nil
        let name = mcpName.trimmingCharacters(in: .whitespacesAndNewlines)
        let command = mcpCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        let args = mcpArgs.split(whereSeparator: \.isWhitespace).map(String.init)
        do {
            _ = try await client.addMcpServer(name: name, command: command, args: args)
            mcpName = ""
            mcpCommand = ""
            mcpArgs = ""
            withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { showCustomMcp = false }
            status = "Added \(name)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func deleteServer(_ server: McpServerItem) async {
        errorMessage = nil
        busyServer = server.id
        defer { busyServer = nil }
        do {
            try await client.deleteMcpServer(id: server.id)
            status = "Removed \(server.name)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

// MARK: - Install Skill sheet

private struct InstallSkillSheet: View {
    let client: ZenForgeClient
    let onInstalled: (String) -> Void

    @Environment(ThemeManager.self) private var themeManager
    @Environment(\.dismiss) private var dismiss

    enum Mode: String, CaseIterable, Identifiable {
        case gitURL, create
        var id: String { rawValue }
        var title: String { self == .gitURL ? "Git URL" : "Create SKILL.md" }
    }

    @State private var mode: Mode = .gitURL
    @State private var gitUrl = ""
    @State private var name = ""
    @State private var skillDescription = ""
    @State private var bodyText = ""
    @State private var busy = false
    @State private var errorMessage: String?

    private var palette: Theme.Palette { themeManager.palette }

    private var canSubmit: Bool {
        switch mode {
        case .gitURL:
            return !gitUrl.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        case .create:
            return !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Install Skill")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(palette.textPrimary)

            Picker("", selection: $mode) {
                ForEach(Mode.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .disabled(busy)

            if mode == .gitURL {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Git repository URL")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(palette.textMuted)
                    sheetField("https://github.com/org/skill-repo", text: $gitUrl)
                    Text("Clones the repo on the server and registers any SKILL.md it contains.")
                        .font(.system(size: 11))
                        .foregroundStyle(palette.textMuted)
                }
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    sheetField("Name (e.g. release-notes)", text: $name)
                    sheetField("Description", text: $skillDescription)
                    TextEditor(text: $bodyText)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(palette.textPrimary)
                        .scrollContentBackground(.hidden)
                        .frame(minHeight: 130)
                        .padding(8)
                        .background(palette.codeBg, in: RoundedRectangle(cornerRadius: 8))
                        .hairline(palette.border, radius: 8)
                }
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 12))
                    .foregroundStyle(Color(hex: 0xFF453A))
                    .lineLimit(3)
            }

            HStack(spacing: 8) {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .pointingHandCursor()
                    .keyboardShortcut(.cancelAction)
                    .disabled(busy)
                Button {
                    Task { await submit() }
                } label: {
                    Label(busy ? "Working…" : (mode == .gitURL ? "Install" : "Create"), systemImage: busy ? "hourglass" : "plus")
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
                .disabled(!canSubmit || busy)
            }
        }
        .padding(20)
        .frame(width: 460)
        .background(palette.sidebar)
    }

    private func sheetField(_ placeholder: String, text: Binding<String>) -> some View {
        TextField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 12.5))
            .foregroundStyle(palette.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(palette.border, radius: 8)
    }

    private func submit() async {
        errorMessage = nil
        busy = true
        defer { busy = false }
        do {
            let item: SkillItem
            switch mode {
            case .gitURL:
                item = try await client.installSkill(
                    gitUrl: gitUrl.trimmingCharacters(in: .whitespacesAndNewlines)
                )
            case .create:
                item = try await client.createSkill(
                    name: name.trimmingCharacters(in: .whitespacesAndNewlines),
                    description: skillDescription.trimmingCharacters(in: .whitespacesAndNewlines),
                    body: bodyText
                )
            }
            onInstalled(item.name)
            dismiss()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
