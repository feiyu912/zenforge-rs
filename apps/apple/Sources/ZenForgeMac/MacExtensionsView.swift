import SwiftUI
import ZenForgeKit

/// Extensions hub: a Qoder/DSH-style Discover grid of curated Skills and MCP
/// servers, plus Installed tabs. Embedded by MacSettingsView's Extensions
/// destination.
struct MacExtensionsView: View {
    let client: ZenForgeClient

    enum HubTab: String, CaseIterable, Identifiable {
        case discover, skills, mcp
        var id: String { rawValue }
        var title: String {
            switch self {
            case .discover: return "Discover"
            case .skills: return "Installed Skills"
            case .mcp: return "Installed MCP"
            }
        }
    }

    enum CardKind: Hashable {
        case skill
        case mcp
    }

    /// Unified row in the Discover grid: either a curated skill or an MCP preset.
    enum DiscoverItem: Identifiable {
        case skill(SkillCatalogItem)
        case mcp(McpPreset)

        var id: String {
            switch self {
            case .skill(let s): return "skill:\(s.id)"
            case .mcp(let p): return "mcp:\(p.name)"
            }
        }

        var title: String {
            switch self {
            case .skill(let s): return s.name
            case .mcp(let p): return p.name
            }
        }

        var category: String {
            switch self {
            case .skill(let s): return s.category
            case .mcp(let p): return p.category
            }
        }

        var detail: String {
            switch self {
            case .skill(let s): return s.description
            case .mcp(let p): return p.descriptionText
            }
        }

        var featured: Bool {
            switch self {
            case .skill(let s): return s.featured
            case .mcp(let p): return p.featured
            }
        }

        var kind: CardKind {
            switch self {
            case .skill: return .skill
            case .mcp: return .mcp
            }
        }

        var symbol: String {
            switch self {
            case .skill(let s):
                switch s.category.lowercased() {
                case "coding": return "chevron.left.forwardslash.chevron.right"
                case "research": return "magnifyingglass"
                case "data": return "cylinder.split.1x2"
                case "productivity": return "checklist"
                case "workflow": return "arrow.triangle.branch"
                default: return "book.closed"
                }
            case .mcp(let p):
                switch p.category.lowercased() {
                case "browser": return "globe"
                case "docs & search": return "doc.text.magnifyingglass"
                case "coding": return "hammer"
                case "data": return "cylinder.split.1x2"
                case "productivity": return "sparkles"
                default: return "puzzlepiece.extension"
                }
            }
        }
    }

    @Environment(ThemeManager.self) private var themeManager

    @State private var tab: HubTab = .discover
    @State private var categoryFilter: String = "All"
    @State private var search = ""
    @State private var showCustomMenu = false
    @State private var showInstallSkill = false
    @State private var showCustomMcp = false
    @State private var mcpName = ""
    @State private var mcpCommand = ""
    @State private var mcpArgs = ""
    @State private var busySkill: String?
    @State private var busyServer: String?
    @State private var busyCatalogSkill: String?
    @State private var busyPreset: String?
    @State private var status: String?
    @State private var errorMessage: String?
    @State private var didLoad = false

    private var palette: Theme.Palette { themeManager.palette }

    private var query: String { search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }

    /// Filters offered as horizontal pills in the Discover tab.
    private let categoryFilters = [
        "All", "Featured", "Coding", "Browser", "Docs & Search", "Data", "Productivity", "Workflow",
    ]

    /// Catalog skills come from the server; fall back to none when offline.
    private var catalogSkills: [SkillCatalogItem] { client.skillCatalog }

    /// MCP presets come from the server when available, else the built-in list.
    private var presets: [McpPreset] {
        client.mcpPresets.isEmpty ? McpPreset.builtIns : client.mcpPresets
    }

    private var allDiscoverItems: [DiscoverItem] {
        catalogSkills.map(DiscoverItem.skill) + presets.map(DiscoverItem.mcp)
    }

    private var filteredDiscoverItems: [DiscoverItem] {
        allDiscoverItems.filter { item in
            if categoryFilter == "Featured" {
                guard item.featured else { return false }
            } else if categoryFilter != "All" {
                guard item.category.caseInsensitiveCompare(categoryFilter) == .orderedSame else {
                    return false
                }
            }
            guard !query.isEmpty else { return true }
            return item.title.lowercased().contains(query)
                || item.detail.lowercased().contains(query)
                || item.category.lowercased().contains(query)
        }
    }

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
            case .discover: discoverTab
            case .skills: skillsTab
            case .mcp: mcpTab
            }
        }
        .sheet(isPresented: $showInstallSkill) {
            InstallSkillSheet(client: client) { status = "Installed \($0)" }
                .environment(themeManager)
        }
        .task {
            guard !didLoad else { return }
            didLoad = true
            if client.skills.isEmpty || client.skillCatalog.isEmpty {
                _ = try? await client.listSkills()
            }
            if client.mcpServers.isEmpty || client.mcpPresets.isEmpty {
                _ = try? await client.listMcpServers()
            }
        }
    }

    // MARK: - Chrome

    private var header: some View {
        VStack(alignment: .leading, spacing: 10) {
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
                    TextField(searchPlaceholder, text: $search)
                        .textFieldStyle(.plain)
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textPrimary)
                }
                .padding(.horizontal, 10)
                .frame(width: 190, height: 28)
                .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
                .hairline(palette.border, radius: 8)

                customMenuButton
            }

            if tab == .discover {
                categoryPills
            }
        }
    }

    private var searchPlaceholder: String {
        switch tab {
        case .discover: return "Search skills and servers…"
        case .skills: return "Search skills…"
        case .mcp: return "Search servers…"
        }
    }

    private var customMenuButton: some View {
        Button {
            withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { showCustomMenu.toggle() }
        } label: {
            Label("Custom", systemImage: "plus")
        }
        .buttonStyle(ThemeSecondaryButton())
        .pointingHandCursor()
        .popover(isPresented: $showCustomMenu, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 2) {
                customMenuRow("Install Skill from Git URL", icon: "link") {
                    showCustomMenu = false
                    showInstallSkill = true
                }
                customMenuRow("Create SKILL.md", icon: "square.and.pencil") {
                    showCustomMenu = false
                    showInstallSkill = true
                }
                customMenuRow("Add Custom MCP Server", icon: "puzzlepiece.extension") {
                    showCustomMenu = false
                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) {
                        tab = .mcp
                        showCustomMcp = true
                    }
                }
            }
            .padding(6)
            .frame(width: 230)
            .background(palette.sidebar)
            .environment(themeManager)
        }
    }

    private func customMenuRow(_ title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
                    .frame(width: 16)
                Text(title)
                    .font(.system(size: 12.5))
                    .foregroundStyle(palette.textPrimary)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
    }

    private var categoryPills: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(categoryFilters, id: \.self) { category in
                    let active = categoryFilter == category
                    Button {
                        withAnimation(.easeOut(duration: 0.15)) { categoryFilter = category }
                    } label: {
                        Text(category)
                            .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                            .foregroundStyle(active ? palette.onAccent : palette.textSecondary)
                            .padding(.horizontal, 10)
                            .frame(height: 24)
                            .background(
                                active ? palette.accentFill : palette.surface,
                                in: Capsule()
                            )
                            .overlay(
                                Capsule().strokeBorder(
                                    active ? Color.clear : palette.border,
                                    lineWidth: 1
                                )
                            )
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .pointingHandCursor()
                }
            }
            .padding(.vertical, 1)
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

    // MARK: - Discover

    private var discoverTab: some View {
        let items = filteredDiscoverItems
        return Group {
            if items.isEmpty {
                emptyState(
                    icon: "sparkles",
                    title: allDiscoverItems.isEmpty ? "Nothing to Discover Yet" : "No Matching Extensions",
                    detail: allDiscoverItems.isEmpty
                        ? "Connect to the server to load the curated catalog."
                        : "Try a different category or search."
                )
            } else {
                ScrollView {
                    LazyVGrid(
                        columns: [GridItem(.flexible(), spacing: 12), GridItem(.flexible(), spacing: 12)],
                        spacing: 12
                    ) {
                        ForEach(items) { item in
                            discoverCard(item)
                        }
                    }
                    .padding(.bottom, 8)
                }
            }
        }
    }

    private func discoverCard(_ item: DiscoverItem) -> some View {
        let installed = isInstalled(item)
        let busy = isBusy(item)
        return VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: item.symbol)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                    .frame(width: 32, height: 32)
                    .background(palette.surfaceHover, in: RoundedRectangle(cornerRadius: 8))
                    .hairline(palette.border, radius: 8)

                VStack(alignment: .leading, spacing: 2) {
                    Text(item.title)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                    categoryPill(item.category, kind: item.kind)
                }
                Spacer(minLength: 0)
            }

            Text(item.detail)
                .font(.system(size: 11.5))
                .foregroundStyle(palette.textSecondary)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)

            Spacer(minLength: 0)

            HStack {
                Spacer(minLength: 0)
                if installed {
                    Label("Installed", systemImage: "checkmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Color(hex: 0x34C759))
                        .padding(.horizontal, 10)
                        .frame(height: 26)
                        .background(Color(hex: 0x34C759).opacity(0.12), in: RoundedRectangle(cornerRadius: 7))
                } else if busy {
                    ProgressView().controlSize(.small)
                        .frame(height: 26)
                } else {
                    Button {
                        Task { await install(item) }
                    } label: {
                        Label("Install", systemImage: "plus")
                    }
                    .buttonStyle(ThemePrimaryButton())
                    .pointingHandCursor()
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, minHeight: 132, alignment: .topLeading)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 12))
        .hairline(palette.border, radius: 12)
    }

    private func categoryPill(_ category: String, kind: CardKind) -> some View {
        let tint = kind == .skill ? palette.accentBlue : palette.textSecondary
        return Text(category.isEmpty ? (kind == .skill ? "Skill" : "MCP") : category.uppercased())
            .font(.system(size: 9, weight: .semibold))
            .foregroundStyle(tint)
            .padding(.horizontal, 6)
            .frame(height: 16)
            .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 5))
    }

    private func isInstalled(_ item: DiscoverItem) -> Bool {
        switch item {
        case .skill(let skill):
            let target = skill.name.lowercased()
            let id = skill.id.lowercased()
            return client.skills.contains {
                $0.name.lowercased() == target || $0.name.lowercased() == id
            }
        case .mcp(let preset):
            return client.mcpServers.contains {
                $0.name.caseInsensitiveCompare(preset.name) == .orderedSame
            }
        }
    }

    private func isBusy(_ item: DiscoverItem) -> Bool {
        switch item {
        case .skill(let skill): return busyCatalogSkill == skill.id
        case .mcp(let preset): return busyPreset == preset.name
        }
    }

    // MARK: - Installed Skills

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
                        ? "Install a skill from the Discover tab, a Git URL, or create a SKILL.md."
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

    // MARK: - Installed MCP

    private var mcpTab: some View {
        VStack(alignment: .leading, spacing: 16) {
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
                            ? "Install a preset from Discover or register a custom stdio server."
                            : "Try a different search."
                    )
                } else {
                    VStack(spacing: 6) { ForEach(filteredServers) { serverRow($0) } }
                }
            }
        }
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

    private func install(_ item: DiscoverItem) async {
        errorMessage = nil
        switch item {
        case .skill(let skill):
            busyCatalogSkill = skill.id
            defer { busyCatalogSkill = nil }
            do {
                _ = try await client.createSkill(
                    name: skill.id,
                    description: skill.description,
                    body: skill.content
                )
                status = "Installed \(skill.name)"
                _ = try? await client.listSkills()
            } catch {
                errorMessage = error.localizedDescription
            }
        case .mcp(let preset):
            await addPreset(preset)
        }
    }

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
