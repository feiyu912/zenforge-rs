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

        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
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
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(InspectorPalette.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }

            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 11))
                    .foregroundStyle(InspectorPalette.danger)
                    .lineLimit(1)
            }

            HStack(spacing: 6) {
                Button {
                    Task { await screenshot(client) }
                } label: {
                    Label(isBusy ? "Capturing…" : "Screenshot", systemImage: "camera")
                }
                .buttonStyle(InspectorSecondaryButton())
                .disabled(isBusy || killed)

                Button {
                    Task { await toggleKill(client, killed: killed) }
                } label: {
                    Label(killed ? "Resume Desktop" : "Stop Desktop",
                          systemImage: killed ? "play.circle" : "stop.circle")
                }
                .buttonStyle(InspectorSecondaryButton())
                .foregroundStyle(killed ? InspectorPalette.success : InspectorPalette.danger)
                .disabled(isBusy)
                Spacer(minLength: 0)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(InspectorPalette.sidebar)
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
        if warn { return InspectorPalette.warn }
        return on ? InspectorPalette.success : InspectorPalette.muted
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
            Rectangle().fill(InspectorPalette.border).frame(height: 1)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let client {
                        details(client)
                    }
                }
                .padding(12)
            }
        }
        .background(InspectorPalette.sidebar)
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
            VStack(spacing: 0) {
                infoRow("Desktop computer-use", value: status.enabled ? "Enabled" : "Disabled")
                separator
                infoRow("Kill switch", value: status.killed ? "Engaged" : "Released")
                separator
                infoRow("Browser MCP", value: status.browserEnabled ? "Enabled" : "Disabled")
                separator
                infoRow("Platform", value: status.platform.isEmpty ? "—" : status.platform)
            }
            .background(InspectorPalette.surface, in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(InspectorPalette.border))
        } else {
            Text("Fetching computer-use status…")
                .font(.system(size: 12))
                .foregroundStyle(InspectorPalette.muted)
        }

        if let errorMessage {
            Label(errorMessage, systemImage: "exclamationmark.triangle")
                .font(.system(size: 11.5))
                .foregroundStyle(InspectorPalette.danger)
        }

        Text("Artifacts")
            .font(.system(size: 11, weight: .semibold))
            .textCase(.uppercase)
            .foregroundStyle(InspectorPalette.muted)
            .padding(.top, 2)
        ArtifactsView()
            .frame(minHeight: 260)
    }

    private var separator: some View {
        Rectangle().fill(InspectorPalette.borderSubtle).frame(height: 1)
    }

    private func infoRow(_ label: String, value: String) -> some View {
        HStack {
            Text(label)
                .font(.system(size: 12))
                .foregroundStyle(InspectorPalette.secondary)
            Spacer(minLength: 0)
            Text(value)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(InspectorPalette.primary)
        }
        .padding(.horizontal, 10)
        .frame(height: 32)
    }
}
