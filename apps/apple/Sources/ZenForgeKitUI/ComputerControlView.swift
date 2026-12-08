import SwiftUI
import ZenForgeKit

// Shared desktop / browser control strip: status badges, one-click screenshot
// (which refreshes artifacts), and the red Stop / Resume kill switch.
// Used by both the macOS and iOS apps.

public struct ComputerControlBar: View {
    @Environment(\.zenforge) private var client

    @State private var isBusy = false
    @State private var errorMessage: String?

    public init() {}

    public var body: some View {
        Group {
            if let client {
                bar(client)
            } else {
                EmptyView()
            }
        }
        .task {
            if let client, client.computerStatus == nil {
                _ = try? await client.fetchComputerStatus()
            }
        }
    }

    private func bar(_ client: ZenForgeClient) -> some View {
        let status = client.computerStatus
        let killed = status?.killed ?? false
        let enabled = status?.enabled ?? false
        let browser = status?.browserEnabled ?? false

        return HStack(spacing: 10) {
            StatusBadge(
                title: "Desktop",
                on: enabled && !killed,
                warn: enabled && killed,
                systemImage: "desktopcomputer"
            )
            StatusBadge(
                title: "Browser MCP",
                on: browser,
                warn: false,
                systemImage: "globe"
            )
            if let platform = status?.platform, !platform.isEmpty {
                Text(platform)
                    .font(.caption2.monospaced())
                    .foregroundStyle(.tertiary)
            }

            Spacer(minLength: 0)

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.caption2)
                    .foregroundStyle(.red)
                    .lineLimit(1)
            }

            Button {
                Task { await screenshot(client) }
            } label: {
                Label(isBusy ? "Capturing…" : "Screenshot", systemImage: "camera")
            }
            .disabled(isBusy || killed)

            Button(role: killed ? nil : .destructive) {
                Task { await toggleKill(client, killed: killed) }
            } label: {
                Label(killed ? "Resume Desktop" : "Stop Desktop",
                      systemImage: killed ? "play.circle" : "stop.circle")
            }
            .tint(killed ? .green : .red)
            .disabled(isBusy)
        }
        .font(.caption)
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.bar)
    }

    private func screenshot(_ client: ZenForgeClient) async {
        isBusy = true
        errorMessage = nil
        defer { isBusy = false }
        do {
            _ = try await client.captureDesktopScreenshot()
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func toggleKill(_ client: ZenForgeClient, killed: Bool) async {
        isBusy = true
        errorMessage = nil
        defer { isBusy = false }
        do {
            if killed {
                _ = try await client.resumeComputer()
            } else {
                _ = try await client.killComputer()
            }
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

private struct StatusBadge: View {
    let title: String
    let on: Bool
    let warn: Bool
    let systemImage: String

    private var color: Color {
        if warn { return .orange }
        return on ? .green : .secondary
    }

    var body: some View {
        Label(title, systemImage: systemImage)
            .font(.caption.weight(.medium))
            .foregroundStyle(color)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(color.opacity(0.14), in: Capsule())
            .overlay(Capsule().strokeBorder(color.opacity(0.3)))
    }
}

/// Full-page desktop & browser control view (macOS detail pane / iOS tab).
public struct ComputerControlView: View {
    @Environment(\.zenforge) private var client
    @State private var errorMessage: String?
    @State private var lastCapture: Date?

    public init() {}

    public var body: some View {
        VStack(spacing: 0) {
            ComputerControlBar()
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let client {
                        details(client)
                    }
                }
                .padding(16)
            }
        }
        .navigationTitle("Desktop & Browser")
        .task {
            if let client, client.computerStatus == nil {
                do { _ = try await client.fetchComputerStatus() } catch { errorMessage = error.localizedDescription }
            }
            if let client, client.artifacts.isEmpty {
                _ = try? await client.listArtifacts()
            }
        }
    }

    @ViewBuilder
    private func details(_ client: ZenForgeClient) -> some View {
        if let status = client.computerStatus {
            LabeledContent("Desktop computer-use", value: status.enabled ? "Enabled" : "Disabled")
            LabeledContent("Kill switch", value: status.killed ? "Engaged" : "Released")
            LabeledContent("Browser MCP", value: status.browserEnabled ? "Enabled" : "Disabled")
            LabeledContent("Platform", value: status.platform.isEmpty ? "—" : status.platform)
        } else {
            Text("Fetching computer-use status…").foregroundStyle(.secondary)
        }

        if let errorMessage {
            Label(errorMessage, systemImage: "exclamationmark.triangle")
                .font(.caption)
                .foregroundStyle(.red)
        }

        Divider()

        Text("Artifacts").font(.headline)
        ArtifactsView()
            .frame(minHeight: 260)
    }
}
