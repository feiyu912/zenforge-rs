import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

struct MacSettingsView: View {
    let client: ZenForgeClient
    @Environment(\.dismiss) private var dismiss

    @State private var serverURL = ServerSettings.resolvedURLString()
    @State private var pairing: PairingStartResponse?
    @State private var devices: [DeviceRecord] = []
    @State private var status: String?
    @State private var errorMessage: String?
    @State private var probe: WebProbeResult?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Settings & Pairing")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundStyle(Theme.textPrimary)
                Spacer()
                Button("Done") { dismiss() }
                    .buttonStyle(ThemeSecondaryButton())
                    .keyboardShortcut(.defaultAction)
            }
            .padding(20)

            Rectangle().fill(Theme.border).frame(height: 1)

            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    connectionSection
                    pairingSection
                    devicesSection
                    webSection
                }
                .padding(20)
            }
        }
        .frame(width: 560, height: 640)
        .background(Theme.sidebar)
        .preferredColorScheme(.dark)
        .task { await refreshDevices() }
    }

    // MARK: - Sections

    private var connectionSection: some View {
        section("Server") {
            HStack(spacing: 8) {
                TextField("http://127.0.0.1:8787", text: $serverURL)
                    .textFieldStyle(.plain)
                    .font(.system(size: 13, design: .monospaced))
                    .foregroundStyle(Theme.textPrimary)
                    .padding(.horizontal, 10)
                    .frame(height: 32)
                    .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
                    .hairline(Theme.border, radius: 8)
                Button("Save") {
                    ServerSettings.saveURL(serverURL)
                    serverURL = ServerSettings.resolvedURLString()
                    status = "Saved. Restart the app to reconnect."
                }
                .buttonStyle(ThemePrimaryButton())
            }
            Text("The Mac app connects to your local `zf-server`. Changes apply on next launch.")
                .font(.system(size: 11.5))
                .foregroundStyle(Theme.textMuted)
        }
    }

    private var pairingSection: some View {
        section("Pair an iPhone") {
            if let pairing {
                let url = pairURL(for: pairing)
                HStack(alignment: .top, spacing: 20) {
                    QRCodeView(url, size: 168)
                    VStack(alignment: .leading, spacing: 10) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("6-digit code")
                                .font(.system(size: 11.5))
                                .foregroundStyle(Theme.textMuted)
                            Text(pairing.code)
                                .font(.system(size: 34, weight: .bold, design: .monospaced))
                                .tracking(5)
                                .foregroundStyle(Theme.textPrimary)
                                .textSelection(.enabled)
                        }
                        VStack(alignment: .leading, spacing: 6) {
                            Text("Pair URL")
                                .font(.system(size: 11.5))
                                .foregroundStyle(Theme.textMuted)
                            Text(url)
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(Theme.textSecondary)
                                .textSelection(.enabled)
                                .lineLimit(3)
                            Button {
                                copy(url)
                                status = "Pair URL copied."
                            } label: {
                                Label("Copy Pair URL", systemImage: "doc.on.doc")
                            }
                            .buttonStyle(ThemeSecondaryButton())
                        }
                    }
                }
                Text("Scan this QR code with the ZenForge iPhone app, or enter the code and server URL manually. Expires \(pairing.expiresAt).")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textMuted)
            }

            Button {
                Task { await startPairing() }
            } label: {
                Label("Start Pairing", systemImage: "qrcode")
            }
            .buttonStyle(ThemePrimaryButton())
        }
    }

    private var devicesSection: some View {
        section("Paired Devices") {
            if devices.isEmpty {
                Text("No devices paired yet.")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.textSecondary)
            } else {
                VStack(spacing: 6) {
                    ForEach(devices) { device in
                        HStack {
                            Image(systemName: "iphone")
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.textSecondary)
                            Text(device.name.isEmpty ? "Unnamed device" : device.name)
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.textPrimary)
                            Spacer()
                            Text(device.createdAt)
                                .font(.system(size: 11))
                                .foregroundStyle(Theme.textMuted)
                            Button("Revoke") {
                                Task { await revoke(device) }
                            }
                            .buttonStyle(ThemeSecondaryButton())
                        }
                        .padding(.horizontal, 10)
                        .frame(height: 38)
                        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 8))
                        .hairline(Theme.border, radius: 8)
                    }
                }
            }
        }
    }

    private var webSection: some View {
        section("Web Search") {
            HStack(spacing: 12) {
                Button {
                    Task { await testWeb() }
                } label: {
                    Label("Test Web Search", systemImage: "magnifyingglass")
                }
                .buttonStyle(ThemeSecondaryButton())
                if let probe {
                    Label(
                        probe.ok ? "\(probe.hits) hits · \(probe.provider) · \(probe.latencyMs)ms"
                                 : (probe.error ?? "Failed"),
                        systemImage: probe.ok ? "checkmark.circle" : "xmark.circle"
                    )
                    .font(.system(size: 11.5))
                    .foregroundStyle(probe.ok ? Color(hex: 0x34C759) : Color(hex: 0xFF453A))
                }
            }
        }
    }

    // MARK: - Helpers

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Theme.textSecondary)
            content()
            if let status, status.lowercased().contains("copied") || status.lowercased().contains("saved") {
                Text(status)
                    .font(.system(size: 11.5))
                    .foregroundStyle(Theme.textMuted)
            }
            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 11.5))
                    .foregroundStyle(Color(hex: 0xFF453A))
            }
        }
    }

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

    private func testWeb() async {
        errorMessage = nil
        do { probe = try await client.testWebSearch() } catch {
            errorMessage = error.localizedDescription
        }
    }
}
