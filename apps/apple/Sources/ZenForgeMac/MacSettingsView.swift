import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacSettingsView: View {
    let client: ZenForgeClient

    @Environment(ThemeManager.self) private var themeManager
    @Environment(\.dismiss) private var dismiss

    enum Tab: String, CaseIterable, Identifiable {
        case appearance, models, web, extensions, devices, server

        var id: String { rawValue }

        var title: String {
            switch self {
            case .appearance: return "Appearance"
            case .models: return "Models"
            case .web: return "Web Search"
            case .extensions: return "Extensions"
            case .devices: return "Devices"
            case .server: return "Server"
            }
        }

        var systemImage: String {
            switch self {
            case .appearance: return "paintpalette"
            case .models: return "sparkles"
            case .web: return "magnifyingglass"
            case .extensions: return "puzzlepiece.extension"
            case .devices: return "iphone"
            case .server: return "server.rack"
            }
        }
    }

    @State private var tab: Tab = .appearance
    @State private var serverURL = ServerSettings.resolvedURLString()
    @State private var pairing: PairingStartResponse?
    @State private var devices: [DeviceRecord] = []
    @State private var status: String?
    @State private var errorMessage: String?

    // Models
    @State private var modelConfig: ModelConfigView?
    @State private var reasoningEffort = "auto"
    @State private var showAddProfile = false
    @State private var newName = ""
    @State private var newProvider = "opencode"
    @State private var newBaseUrl = ""
    @State private var newModel = ""
    @State private var newApiKey = ""
    @State private var modelProbe: ModelProbeResult?
    @State private var testingModel = false
    @State private var busyProfileID: String?

    // Web Search
    @State private var webConfig: WebConfigView?
    @State private var searxngUrl = ""
    @State private var jinaFallback = true
    @State private var rrfMerge = false
    @State private var exaKey = ""
    @State private var tavilyKey = ""
    @State private var braveKey = ""
    @State private var webProbe: WebProbeResult?
    @State private var testingWeb = false

    private let providerPresets: [(id: String, label: String, baseUrl: String, model: String)] = [
        ("opencode", "OpenCode Zen", "https://opencode.ai/zen/v1", "big-pickle"),
        ("openai", "OpenAI", "https://api.openai.com/v1", "gpt-4o-mini"),
        ("anthropic", "Anthropic", "https://api.anthropic.com", "claude-sonnet-4-5"),
        ("fake", "Fake (offline)", "", "fake"),
    ]

    private var palette: Theme.Palette { themeManager.palette }

    /// Efforts the active model accepts; falls back to the server default ladder.
    private var supportedEfforts: [String] {
        let list = client.modelConfigView?.supportedEfforts ?? modelConfig?.supportedEfforts ?? []
        return list.isEmpty ? ModelConfigView.defaultSupportedEfforts : list
    }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
            Rectangle().fill(palette.border).frame(width: 1)
            VStack(spacing: 0) {
                header
                Rectangle().fill(palette.borderSubtle).frame(height: 1)
                ScrollView {
                    VStack(alignment: .leading, spacing: 20) {
                        switch tab {
                        case .appearance: appearanceTab
                        case .models: modelsTab
                        case .web: webTab
                        case .extensions: extensionsTab
                        case .devices: devicesTab
                        case .server: serverTab
                        }
                    }
                    .padding(22)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                if let errorMessage {
                    HStack(spacing: 6) {
                        Image(systemName: "exclamationmark.triangle")
                            .font(.system(size: 11.5))
                        Text(errorMessage)
                            .font(.system(size: 11.5))
                            .lineLimit(2)
                        Spacer(minLength: 0)
                    }
                    .foregroundStyle(Color(hex: 0xFF453A))
                    .padding(.horizontal, 20)
                    .padding(.vertical, 8)
                    .background(palette.surface)
                }
            }
        }
        .frame(minWidth: 860, minHeight: 620)
        .background(palette.canvas)
        .preferredColorScheme(themeManager.theme.colorScheme)
        .task {
            await refreshDevices()
            await refreshModelConfig()
            await refreshWebConfig()
        }
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("Settings")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(palette.textPrimary)
                .padding(.horizontal, 10)
                .padding(.bottom, 10)

            ForEach(Tab.allCases) { item in
                let active = tab == item
                Button {
                    withAnimation(.easeOut(duration: 0.15)) { tab = item }
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: item.systemImage)
                            .font(.system(size: 12))
                            .frame(width: 16)
                        Text(item.title)
                            .font(.system(size: 12.5, weight: active ? .semibold : .regular))
                        Spacer(minLength: 0)
                    }
                    .foregroundStyle(active ? palette.textPrimary : palette.textSecondary)
                    .padding(.horizontal, 10)
                    .frame(height: 30)
                    .background(active ? palette.surfaceHover : .clear, in: RoundedRectangle(cornerRadius: 7))
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .pointingHandCursor()
            }

            Spacer(minLength: 0)
            Text(client.baseURL.absoluteString)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(palette.textMuted)
                .lineLimit(1)
                .truncationMode(.middle)
                .padding(.horizontal, 10)
        }
        .padding(.top, 20)
        .padding(.horizontal, 12)
        .padding(.bottom, 14)
        .frame(width: 196, alignment: .leading)
        .frame(maxHeight: .infinity, alignment: .topLeading)
        .background(palette.sidebar)
    }

    // MARK: - Header

    private var header: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(tab.title)
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                Text(client.baseURL.absoluteString)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(palette.textMuted)
                    .lineLimit(1)
            }
            Spacer()
            if let status {
                Text(status)
                    .font(.system(size: 11.5))
                    .foregroundStyle(status.contains("Error") ? Color(hex: 0xFF453A) : palette.textMuted)
                    .lineLimit(1)
            }
            Button("Done") { dismiss() }
                .buttonStyle(ThemeSecondaryButton())
                .pointingHandCursor()
                .keyboardShortcut(.defaultAction)
        }
        .padding(.horizontal, 22)
        .padding(.vertical, 16)
        .background(palette.sidebar.opacity(0.6))
    }

    // MARK: - Appearance tab

    private var appearanceTab: some View {
        section("Theme") {
            LazyVGrid(columns: [GridItem(.flexible(), spacing: 12), GridItem(.flexible(), spacing: 12)], spacing: 12) {
                ForEach(AppTheme.allCases) { candidate in
                    themeSwatchCard(candidate)
                }
            }
            Text("Switching a theme updates every window instantly and is remembered across launches.")
                .font(.system(size: 11))
                .foregroundStyle(palette.textMuted)
        }
    }

    private func themeSwatchCard(_ candidate: AppTheme) -> some View {
        let active = themeManager.theme == candidate
        let p = candidate.palette
        return VStack(alignment: .leading, spacing: 10) {
            RoundedRectangle(cornerRadius: 8)
                .fill(p.canvas)
                .frame(height: 64)
                .overlay(alignment: .topLeading) {
                    RoundedRectangle(cornerRadius: 8)
                        .fill(p.sidebar)
                        .frame(width: 42)
                }
                .overlay(alignment: .bottomLeading) {
                    HStack(spacing: 5) {
                        Circle().fill(p.accentBlue).frame(width: 9, height: 9)
                        Capsule().fill(p.accentFill).frame(width: 38, height: 9)
                    }
                    .padding(.leading, 10)
                    .padding(.bottom, 10)
                }
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(p.border, lineWidth: 1))

            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(candidate.title)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                    if candidate == .warmSage {
                        Text("Qoder")
                            .font(.system(size: 9.5, weight: .semibold))
                            .foregroundStyle(palette.accentBlue)
                            .padding(.horizontal, 5)
                            .frame(height: 16)
                            .background(palette.accentBlue.opacity(0.14), in: RoundedRectangle(cornerRadius: 4))
                    }
                }
                Text(candidate.subtitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.textSecondary)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 12))
        .hairline(active ? palette.accentBlue : palette.border, radius: 12)
        .overlay(alignment: .topTrailing) {
            if active {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 15))
                    .foregroundStyle(palette.accentBlue)
                    .padding(8)
            }
        }
        .contentShape(Rectangle())
        .pointingHandCursor()
        .onTapGesture {
            withAnimation(.easeOut(duration: 0.18)) { themeManager.select(candidate) }
            status = "Theme: \(candidate.title)"
        }
    }

    // MARK: - Models tab

    private var modelsTab: some View {
        VStack(alignment: .leading, spacing: 20) {
            section("Model Profiles") {
                if let modelConfig, !modelConfig.profiles.isEmpty {
                    VStack(spacing: 6) {
                        ForEach(modelConfig.profiles) { profile in
                            profileRow(profile)
                        }
                    }
                } else {
                    Text("No profiles configured yet. Add one below.")
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textSecondary)
                }
                Button {
                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) {
                        showAddProfile.toggle()
                    }
                } label: {
                    Label(showAddProfile ? "Close" : "Add Profile", systemImage: showAddProfile ? "xmark" : "plus")
                }
                .buttonStyle(ThemeSecondaryButton())
                .pointingHandCursor()
            }

            if showAddProfile {
                addProfileSection
            }

            section("Reasoning Effort") {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 88), spacing: 6)], alignment: .leading, spacing: 6) {
                    ForEach(supportedEfforts, id: \.self) { option in
                        reasoningChip(option)
                    }
                }
                Text("First token budget hint forwarded to the provider. Options follow the active profile.")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.textMuted)
            }

            section("Connectivity") {
                HStack(spacing: 10) {
                    Button {
                        Task { await testModel() }
                    } label: {
                        Label(testingModel ? "Testing…" : "Test Model", systemImage: "bolt")
                    }
                    .buttonStyle(ThemePrimaryButton())
                    .pointingHandCursor()
                    .disabled(testingModel)

                    if let modelProbe {
                        if modelProbe.ok {
                            Label(probeSummary(modelProbe), systemImage: "checkmark.circle")
                                .font(.system(size: 11.5))
                                .foregroundStyle(Color(hex: 0x34C759))
                                .lineLimit(2)
                        } else {
                            Label(modelProbe.error ?? "Failed", systemImage: "xmark.circle")
                                .font(.system(size: 11.5))
                                .foregroundStyle(Color(hex: 0xFF453A))
                                .lineLimit(2)
                        }
                    }
                }
            }
        }
    }

    private func reasoningChip(_ option: String) -> some View {
        let active = reasoningEffort == option
        return Button {
            Task { await setReasoning(option) }
        } label: {
            Text(effortLabel(option))
                .font(.system(size: 12, weight: active ? .semibold : .regular))
                .foregroundStyle(active ? palette.textPrimary : palette.textSecondary)
                .frame(maxWidth: .infinity)
                .frame(height: 28)
                .background(active ? palette.surfaceHover : palette.surface, in: RoundedRectangle(cornerRadius: 8))
                .hairline(active ? palette.accentBlue : palette.border, radius: 8)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
    }

    private func effortLabel(_ option: String) -> String {
        switch option.lowercased() {
        case "off": return "Off"
        case "auto": return "Auto"
        case "low": return "Low"
        case "medium": return "Medium"
        case "high": return "High"
        case "xhigh": return "Extra High"
        case "max": return "Max"
        default: return option.capitalized
        }
    }

    private func profileRow(_ profile: ModelProfileView) -> some View {
        let active = profile.active || (modelConfig?.activeProfile == profile.id)
        let busy = busyProfileID == profile.id
        return Button {
            if !active { Task { await activate(profile) } }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: active ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 13))
                    .foregroundStyle(active ? palette.accentBlue : palette.textMuted)
                VStack(alignment: .leading, spacing: 2) {
                    Text(profile.name)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                    Text("\(profile.provider) · \(profile.model.isEmpty ? "default" : profile.model)")
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textMuted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                if active {
                    Text("ACTIVE")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.accentBlue)
                        .padding(.horizontal, 6)
                        .frame(height: 18)
                        .background(palette.accentBlue.opacity(0.14), in: RoundedRectangle(cornerRadius: 5))
                } else if busy {
                    ProgressView().controlSize(.small)
                } else {
                    Text("Click to activate")
                        .font(.system(size: 11))
                        .foregroundStyle(palette.textMuted)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 44)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 9))
            .hairline(active ? palette.accentBlue.opacity(0.6) : palette.border, radius: 9)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .disabled(active || busy)
    }

    private var addProfileSection: some View {
        section("New Profile") {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    ForEach(providerPresets, id: \.id) { preset in
                        let active = newProvider == preset.id
                        Button {
                            newProvider = preset.id
                            newBaseUrl = preset.baseUrl
                            newModel = preset.model
                        } label: {
                            Text(preset.label)
                                .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                                .foregroundStyle(active ? palette.textPrimary : palette.textSecondary)
                                .padding(.horizontal, 10)
                                .frame(height: 26)
                                .background(active ? palette.surfaceHover : palette.surface, in: RoundedRectangle(cornerRadius: 7))
                                .hairline(active ? palette.accentBlue : palette.border, radius: 7)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .pointingHandCursor()
                    }
                    Spacer(minLength: 0)
                }
                settingsField("Name (optional)", text: $newName)
                settingsField("Base URL", text: $newBaseUrl)
                settingsField("Model ID", text: $newModel)
                settingsSecureField("API Key (optional for fake)", text: $newApiKey)
            }
            HStack(spacing: 8) {
                Spacer()
                Button("Save Profile") {
                    Task { await saveProfile() }
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
                .disabled(newProvider != "fake" && (newModel.trimmingCharacters(in: .whitespaces).isEmpty))
            }
        }
    }

    private func probeSummary(_ result: ModelProbeResult) -> String {
        var parts = ["OK"]
        if let latency = result.latencyMs { parts.append("\(latency)ms") }
        if let reply = result.reply, !reply.isEmpty { parts.append("“\(reply)”") }
        return parts.joined(separator: " · ")
    }

    // MARK: - Web Search tab

    private var webTab: some View {
        VStack(alignment: .leading, spacing: 20) {
            section("Retrieval") {
                settingsField("SearXNG URL (optional, free)", text: $searxngUrl)
                settingsToggle("Jina Reader fallback (short JS pages)", isOn: $jinaFallback)
                settingsToggle("RRF merge providers in parallel", isOn: $rrfMerge)
            }
            section("API Keys") {
                settingsSecureField(
                    webConfig?.exaApiKeySet == true ? "Exa API Key (set — blank keeps it)" : "Exa API Key (optional)",
                    text: $exaKey
                )
                settingsSecureField(
                    webConfig?.tavilyApiKeySet == true ? "Tavily API Key (set — blank keeps it)" : "Tavily API Key (optional)",
                    text: $tavilyKey
                )
                settingsSecureField(
                    webConfig?.braveApiKeySet == true ? "Brave API Key (set — blank keeps it)" : "Brave API Key (optional)",
                    text: $braveKey
                )
            }
            HStack(spacing: 10) {
                Button("Save") {
                    Task { await saveWeb() }
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
                Button {
                    Task { await testWeb() }
                } label: {
                    Label(testingWeb ? "Testing…" : "Test Search", systemImage: "magnifyingglass")
                }
                .buttonStyle(ThemeSecondaryButton())
                .pointingHandCursor()
                .disabled(testingWeb)
                if let webProbe {
                    if webProbe.ok {
                        Label(
                            "\(webProbe.hits) hits · \(webProbe.provider) · \(webProbe.latencyMs)ms",
                            systemImage: "checkmark.circle"
                        )
                        .font(.system(size: 11.5))
                        .foregroundStyle(Color(hex: 0x34C759))
                    } else {
                        Label(webProbe.error ?? "Failed", systemImage: "xmark.circle")
                            .font(.system(size: 11.5))
                            .foregroundStyle(Color(hex: 0xFF453A))
                            .lineLimit(2)
                    }
                }
            }
        }
    }

    // MARK: - Extensions tab

    private var extensionsTab: some View {
        MacExtensionsView(client: client)
    }

    // MARK: - Devices tab

    private var devicesTab: some View {
        VStack(alignment: .leading, spacing: 20) {
            section("Pair an iPhone") {
                if let pairing {
                    let url = pairURL(for: pairing)
                    HStack(alignment: .top, spacing: 20) {
                        QRCodeView(url, size: 168)
                        VStack(alignment: .leading, spacing: 10) {
                            VStack(alignment: .leading, spacing: 4) {
                                Text("6-digit code")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(palette.textMuted)
                                Text(pairing.code)
                                    .font(.system(size: 34, weight: .bold, design: .monospaced))
                                    .tracking(5)
                                    .foregroundStyle(palette.textPrimary)
                                    .textSelection(.enabled)
                            }
                            VStack(alignment: .leading, spacing: 6) {
                                Text("Pair URL")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(palette.textMuted)
                                Text(url)
                                    .font(.system(size: 12, design: .monospaced))
                                    .foregroundStyle(palette.textSecondary)
                                    .textSelection(.enabled)
                                    .lineLimit(3)
                                Button {
                                    copy(url)
                                    status = "Pair URL copied."
                                } label: {
                                    Label("Copy Pair URL", systemImage: "doc.on.doc")
                                }
                                .buttonStyle(ThemeSecondaryButton())
                                .pointingHandCursor()
                            }
                        }
                    }
                    Text("Scan this QR code with the ZenForge iPhone app, or enter the code and server URL manually. Expires \(pairing.expiresAt).")
                        .font(.system(size: 11))
                        .foregroundStyle(palette.textMuted)
                }

                Button {
                    Task { await startPairing() }
                } label: {
                    Label("Start Pairing", systemImage: "qrcode")
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
            }

            section("Paired Devices") {
                if devices.isEmpty {
                    Text("No devices paired yet.")
                        .font(.system(size: 13))
                        .foregroundStyle(palette.textSecondary)
                } else {
                    VStack(spacing: 6) {
                        ForEach(devices) { device in
                            HStack {
                                Image(systemName: "iphone")
                                    .font(.system(size: 12))
                                    .foregroundStyle(palette.textSecondary)
                                Text(device.name.isEmpty ? "Unnamed device" : device.name)
                                    .font(.system(size: 13))
                                    .foregroundStyle(palette.textPrimary)
                                Spacer()
                                Text(device.createdAt)
                                    .font(.system(size: 11))
                                    .foregroundStyle(palette.textMuted)
                                Button("Revoke") {
                                    Task { await revoke(device) }
                                }
                                .buttonStyle(ThemeSecondaryButton())
                                .pointingHandCursor()
                            }
                            .padding(.horizontal, 10)
                            .frame(height: 38)
                            .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
                            .hairline(palette.border, radius: 8)
                        }
                    }
                }
            }
        }
    }

    // MARK: - Server tab

    private var serverTab: some View {
        section("Server") {
            HStack(spacing: 8) {
                settingsField("http://127.0.0.1:8787", text: $serverURL)
                Button("Save") {
                    ServerSettings.saveURL(serverURL)
                    serverURL = ServerSettings.resolvedURLString()
                    status = "Saved. Restart the app to reconnect."
                }
                .buttonStyle(ThemePrimaryButton())
                .pointingHandCursor()
            }
            Text("The Mac app connects to your local `zf-server`. Changes apply on next launch.")
                .font(.system(size: 11.5))
                .foregroundStyle(palette.textMuted)
        }
    }

    // MARK: - Building blocks

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .textCase(.uppercase)
                .foregroundStyle(palette.textMuted)
                .tracking(0.4)
            content()
        }
    }

    private func settingsField(_ placeholder: String, text: Binding<String>) -> some View {
        TextField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .foregroundStyle(palette.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(palette.border, radius: 8)
    }

    private func settingsSecureField(_ placeholder: String, text: Binding<String>) -> some View {
        SecureField(placeholder, text: text)
            .textFieldStyle(.plain)
            .font(.system(size: 13))
            .foregroundStyle(palette.textPrimary)
            .padding(.horizontal, 10)
            .frame(height: 32)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 8))
            .hairline(palette.border, radius: 8)
    }

    private func settingsToggle(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) {
            Text(title)
                .font(.system(size: 12.5))
                .foregroundStyle(palette.textPrimary)
        }
        .toggleStyle(.switch)
        .tint(palette.accentBlue)
    }

    // MARK: - Helpers

    private func pairURL(for pairing: PairingStartResponse) -> String {
        var components = URLComponents(url: client.baseURL, resolvingAgainstBaseURL: false)
        // A phone on the LAN cannot reach the Mac's `127.0.0.1`; prefer the
        // LAN IP advertised by the server when it is present.
        if let lanIp = pairing.lanIp, !lanIp.isEmpty {
            components?.host = lanIp
        }
        // `pair_path` is `/#pair=123456`; keep its fragment, falling back to
        // the code so older servers still produce a scannable URL.
        let fragment: String
        if let hashIndex = pairing.pairPath.firstIndex(of: "#"), hashIndex < pairing.pairPath.endIndex {
            fragment = String(pairing.pairPath[pairing.pairPath.index(after: hashIndex)...])
        } else {
            fragment = "pair=\(pairing.code)"
        }
        components?.fragment = fragment
        return components?.url?.absoluteString ?? "\(client.baseURL.absoluteString)#\(fragment)"
    }

    private func copy(_ string: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(string, forType: .string)
    }

    private func applyModelConfig(_ config: ModelConfigView) {
        modelConfig = config
        reasoningEffort = config.reasoningEffort.isEmpty ? "auto" : config.reasoningEffort
    }

    private func refreshModelConfig() async {
        do {
            applyModelConfig(try await client.modelConfig())
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func refreshWebConfig() async {
        do {
            let config = try await client.webConfig()
            webConfig = config
            searxngUrl = config.searxngUrl
            jinaFallback = config.jinaFallback
            rrfMerge = config.rrfMerge
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func activate(_ profile: ModelProfileView) async {
        errorMessage = nil
        busyProfileID = profile.id
        defer { busyProfileID = nil }
        do {
            applyModelConfig(try await client.activateModelProfile(id: profile.id))
            status = "Activated \(profile.name)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func saveProfile() async {
        errorMessage = nil
        do {
            let updated = try await client.saveModelProfile(
                name: newName.trimmingCharacters(in: .whitespacesAndNewlines),
                provider: newProvider,
                baseUrl: newBaseUrl.trimmingCharacters(in: .whitespacesAndNewlines),
                model: newModel.trimmingCharacters(in: .whitespacesAndNewlines),
                apiKey: newApiKey
            )
            applyModelConfig(updated)
            newName = ""
            newBaseUrl = ""
            newModel = ""
            newApiKey = ""
            withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { showAddProfile = false }
            status = "Profile saved"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func setReasoning(_ effort: String) async {
        errorMessage = nil
        reasoningEffort = effort
        do {
            applyModelConfig(try await client.setReasoningEffort(effort))
            status = "Reasoning: \(effort)"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func testModel() async {
        errorMessage = nil
        testingModel = true
        defer { testingModel = false }
        do {
            modelProbe = try await client.testModelConfig()
        } catch {
            modelProbe = nil
            errorMessage = error.localizedDescription
        }
    }

    private func saveWeb() async {
        errorMessage = nil
        do {
            let config = try await client.saveWebConfig(
                searxngUrl: searxngUrl.trimmingCharacters(in: .whitespacesAndNewlines),
                jinaFallback: jinaFallback,
                rrfMerge: rrfMerge,
                exaKey: exaKey.trimmingCharacters(in: .whitespacesAndNewlines),
                tavilyKey: tavilyKey.trimmingCharacters(in: .whitespacesAndNewlines),
                braveKey: braveKey.trimmingCharacters(in: .whitespacesAndNewlines)
            )
            webConfig = config
            searxngUrl = config.searxngUrl
            jinaFallback = config.jinaFallback
            rrfMerge = config.rrfMerge
            exaKey = ""
            tavilyKey = ""
            braveKey = ""
            status = "Web config saved"
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func testWeb() async {
        errorMessage = nil
        testingWeb = true
        defer { testingWeb = false }
        do {
            webProbe = try await client.testWebSearch()
        } catch {
            webProbe = nil
            errorMessage = error.localizedDescription
        }
    }

    private func startPairing() async {
        errorMessage = nil
        status = nil
        do {
            pairing = try await client.startPairing()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func refreshDevices() async {
        do { devices = try await client.listDevices() } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func revoke(_ device: DeviceRecord) async {
        do {
            try await client.revokeDevice(id: device.id)
            devices = try await client.listDevices()
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}
