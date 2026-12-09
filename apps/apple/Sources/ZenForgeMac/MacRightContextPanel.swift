import AppKit
import SwiftUI
import ZenForgeKit

/// Qoder-style "Task Context" side panel: four compact themed cards summarizing
/// the environment, pending approvals, latest team run and recent artifacts.
struct MacRightContextPanel: View {
    let client: ZenForgeClient
    let onOpenTeams: () -> Void

    @Environment(ThemeManager.self) private var themeManager
    private var p: Theme.Palette { themeManager.palette }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                header
                environmentCard
                approvalsCard
                teamsCard
                artifactsCard
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 14)
            .padding(.top, 4)
        }
        .background(p.sidebar)
    }

    private var header: some View {
        HStack(spacing: 6) {
            Image(systemName: "square.stack.3d.up")
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(p.textSecondary)
            Text("Task Context")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(p.textPrimary)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 2)
        .padding(.top, 2)
    }

    // MARK: - Cards

    private func card<Content: View>(_ title: String, icon: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(p.textMuted)
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
                    .textCase(.uppercase)
                    .tracking(0.4)
                    .foregroundStyle(p.textMuted)
                Spacer(minLength: 0)
            }
            content()
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 10))
        .hairline(p.border, radius: 10)
    }

    private var environmentCard: some View {
        let workspace = client.currentWorkspace
        let name = workspace.isEmpty ? "No Workspace" : ZenForgeClient.workspaceName(of: workspace)
        return card("Environment", icon: "folder") {
            VStack(alignment: .leading, spacing: 6) {
                Text(name)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(p.textPrimary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                if !workspace.isEmpty {
                    Text(workspace)
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(p.textMuted)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            keyValueRow(icon: "arrow.triangle.branch", label: "Branch", value: client.runtimeConfig?.gitBranch ?? "—")
            keyValueRow(
                icon: "shippingbox",
                label: "Sandbox",
                value: (client.runtimeConfig?.sandboxMode.isEmpty ?? true) ? "—" : (client.runtimeConfig?.sandboxMode ?? "—")
            )
            if client.computerStatus?.enabled == true {
                killSwitchRow
            }
        }
    }

    private var killSwitchRow: some View {
        let killed = client.computerStatus?.killed == true
        return HStack(spacing: 8) {
            Image(systemName: killed ? "checkmark.shield.fill" : "power")
                .font(.system(size: 11))
                .foregroundStyle(killed ? Color(hex: 0x34C759) : Color(hex: 0xFF453A))
            Text(killed ? "Kill Switch Engaged" : "Desktop Kill Switch")
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(p.textSecondary)
            Spacer(minLength: 0)
            if killed {
                Button("Resume") { Task { _ = try? await client.resumeComputer() } }
                    .buttonStyle(ThemeSecondaryButton())
                    .pointingHandCursor()
            } else {
                Button("Kill") { Task { _ = try? await client.killComputer() } }
                    .buttonStyle(ThemeSecondaryButton())
                    .foregroundStyle(Color(hex: 0xFF453A))
                    .pointingHandCursor()
            }
        }
    }

    private var approvalsCard: some View {
        card("Pending Approvals", icon: "checkmark.shield") {
            if client.approvals.isEmpty {
                allClear
            } else {
                ForEach(client.approvals) { approval in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(approval.reason.isEmpty ? (approval.kindType.isEmpty ? "Approval required" : approval.kindType) : approval.reason)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(p.textPrimary)
                            .lineLimit(2)
                        HStack(spacing: 6) {
                            Spacer(minLength: 0)
                            Button("Deny") {
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .denied) }
                            }
                            .buttonStyle(ThemeSecondaryButton())
                            .pointingHandCursor()
                            Button("Approve") {
                                Task { _ = try? await client.resolveApproval(id: approval.id, decision: .approved) }
                            }
                            .buttonStyle(ThemePrimaryButton())
                            .pointingHandCursor()
                        }
                    }
                }
            }
        }
    }

    private var allClear: some View {
        HStack(spacing: 7) {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 12))
                .foregroundStyle(Color(hex: 0x34C759))
            Text("All clear")
                .font(.system(size: 12))
                .foregroundStyle(p.textSecondary)
            Spacer(minLength: 0)
        }
    }

    private var teamsCard: some View {
        let latest = client.teams.last
        return card("Teams", icon: "person.3") {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(latest?.teamId ?? "No Teams Yet")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(p.textPrimary)
                        .lineLimit(1)
                    Text(latest.map { $0.status.isEmpty ? "Unknown" : $0.status } ?? "Launch a multi-agent team run")
                        .font(.system(size: 11))
                        .foregroundStyle(p.textMuted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
                Button("Open") { onOpenTeams() }
                    .buttonStyle(ThemeSecondaryButton())
                    .pointingHandCursor()
            }
        }
    }

    private var artifactsCard: some View {
        card("Artifacts", icon: "photo.on.rectangle") {
            if client.artifacts.isEmpty {
                Text("No artifacts yet")
                    .font(.system(size: 11.5))
                    .foregroundStyle(p.textMuted)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(client.artifacts.prefix(12)) { meta in
                            artifactThumb(meta)
                        }
                    }
                    .padding(.vertical, 1)
                }
            }
        }
    }

    private func artifactThumb(_ meta: ArtifactMeta) -> some View {
        let isImage = meta.mimeType.lowercased().hasPrefix("image/")
        let url = client.artifactURL(id: meta.id)
        return Group {
            if isImage {
                AsyncImage(url: url) { phase in
                    switch phase {
                    case .success(let image): image.resizable().scaledToFill()
                    default: thumbPlaceholder("photo")
                    }
                }
            } else {
                thumbPlaceholder("doc.fill")
            }
        }
        .frame(width: 64, height: 52)
        .clipShape(RoundedRectangle(cornerRadius: 7))
        .hairline(p.border, radius: 7)
        .help(meta.filename)
    }

    private func thumbPlaceholder(_ icon: String) -> some View {
        ZStack {
            p.codeBg
            Image(systemName: icon)
                .font(.system(size: 14))
                .foregroundStyle(p.textMuted)
        }
    }

    // MARK: - Rows

    private func keyValueRow(icon: String, label: String, value: String) -> some View {
        HStack(spacing: 7) {
            Image(systemName: icon)
                .font(.system(size: 11))
                .foregroundStyle(p.textMuted)
                .frame(width: 14)
            Text(label)
                .font(.system(size: 11.5))
                .foregroundStyle(p.textSecondary)
            Spacer(minLength: 4)
            Text(value)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(p.textPrimary)
                .lineLimit(1)
                .truncationMode(.tail)
        }
    }
}
