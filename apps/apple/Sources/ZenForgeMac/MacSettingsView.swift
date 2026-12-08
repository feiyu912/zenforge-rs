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
                Text("Settings & Pairing").font(.title2.bold())
                Spacer()
                Button("Done") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
            .padding(20)

            Divider()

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
        .task { await refreshDevices() }
    }

    // MARK: - Sections

    private var connectionSection: some View {
        section("Server") {
            HStack {
                TextField("http://127.0.0.1:8787", text: $serverURL)
                    .textFieldStyle(.roundedBorder)
                Button("Save") {
                    ServerSettings.saveURL(serverURL)
                    serverURL = ServerSettings.resolvedURLString()
                    status = "Saved. Restart the app to reconnect."
                }
            }
            Text("The Mac app connects to your local `zf-server`. Changes apply on next launch.")
                .font(.caption)
                .foregroundStyle(.secondary)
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
                            Text("6-digit code").font(.caption).foregroundStyle(.secondary)
                            Text(pairing.code)
                                .font(.system(size: 36, weight: .bold, design: .monospaced))
                                .tracking(5)
                                .textSelection(.enabled)
                        }
                        VStack(alignment: .leading, spacing: 6) {
                            Text("Pair URL").font(.caption).foregroundStyle(.secondary)
                            Text(url)
                                .font(.callout.monospaced())
                                .textSelection(.enabled)
                                .lineLimit(3)
                            Button {
                                copy(url)
                                status = "Pair URL copied."
                            } label: {
                                Label("Copy Pair URL", systemImage: "doc.on.doc")
                            }
                        }
                    }
                }
                Text("Scan this QR code with the ZenForge iPhone app, or enter the code and server URL manually. Expires \(pairing.expiresAt).")
                    .font(.caption2)
                    .foregroundStyle(.tertiary)
            }

            Button {
                Task { await startPairing() }
            } label: {
                Label("Start Pairing", systemImage: "qrcode")
            }
            .buttonStyle(.borderedProminent)
        }
    }

    private var devicesSection: some View {
        section("Paired Devices") {
            if devices.isEmpty {
                Text("No devices paired yet.").font(.callout).foregroundStyle(.secondary)
            } else {
                ForEach(devices) { device in
                    HStack {
                        Label(device.name.isEmpty ? "Unnamed device" : device.name, systemImage: "iphone")
                        Spacer()
                        Text(device.createdAt).font(.caption).foregroundStyle(.tertiary)
                        Button("Revoke", role: .destructive) {
                            Task { await revoke(device) }
                        }
                        .controlSize(.small)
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
                if let probe {
                    Label(
                        probe.ok ? "\(probe.hits) hits · \(probe.provider) · \(probe.latencyMs)ms"
                                 : (probe.error ?? "Failed"),
                        systemImage: probe.ok ? "checkmark.circle" : "xmark.circle"
                    )
                    .font(.caption)
                    .foregroundStyle(probe.ok ? .green : .red)
                }
            }
        }
    }

    // MARK: - Helpers

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title).font(.headline)
            content()
            if let status, status.lowercased().contains("copied") || status.lowercased().contains("saved") {
                Text(status).font(.caption).foregroundStyle(.secondary)
            }
            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.red)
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
