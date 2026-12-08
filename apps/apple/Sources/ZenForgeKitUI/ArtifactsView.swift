import SwiftUI
import ZenForgeKit

// Shared artifacts gallery: grid of images (authenticated AsyncImage) and
// file cards, with a full-size detail sheet showing SHA-256 and byte size.
// Used by both the macOS and iOS apps.

public struct ArtifactsView: View {
    @Environment(\.zenforge) private var client
    @State private var selected: ArtifactMeta?
    @State private var errorMessage: String?

    public init() {}

    private let columns = [
        GridItem(.adaptive(minimum: 160, maximum: 240), spacing: 12)
    ]

    public var body: some View {
        Group {
            if let client {
                gallery(client)
            } else {
                Text("Not Connected")
                    .font(.system(size: 12))
                    .foregroundStyle(InspectorPalette.muted)
            }
        }
        .background(InspectorPalette.sidebar)
        .task {
            if let client, client.artifacts.isEmpty {
                do { _ = try await client.listArtifacts() } catch { errorMessage = error.localizedDescription }
            }
        }
        .sheet(item: $selected) { meta in
            ArtifactDetailSheet(meta: meta, url: client?.artifactURL(id: meta.id))
                .environment(\.zenforge, client)
        }
    }

    @ViewBuilder
    private func gallery(_ client: ZenForgeClient) -> some View {
        if client.artifacts.isEmpty {
            VStack(spacing: 8) {
                Image(systemName: "photo.on.rectangle")
                    .font(.system(size: 20))
                    .foregroundStyle(InspectorPalette.muted)
                Text("No Artifacts Yet")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(InspectorPalette.secondary)
                Text("Screenshots and generated files show up here.")
                    .font(.system(size: 11.5))
                    .foregroundStyle(InspectorPalette.muted)
                    .multilineTextAlignment(.center)
                Button("Refresh") { Task { await refresh(client) } }
                    .buttonStyle(InspectorSecondaryButton())
                    .padding(.top, 2)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 40)
            .padding(.horizontal, 16)
        } else {
            ScrollView {
                if let errorMessage {
                    Label(errorMessage, systemImage: "exclamationmark.triangle")
                        .font(.system(size: 11.5))
                        .foregroundStyle(InspectorPalette.danger)
                        .padding(.horizontal)
                }
                LazyVGrid(columns: columns, spacing: 10) {
                    ForEach(client.artifacts) { meta in
                        Button {
                            selected = meta
                        } label: {
                            ArtifactCard(
                                meta: meta,
                                url: client.artifactURL(id: meta.id)
                            )
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(12)
            }
        }
    }

    private func refresh(_ client: ZenForgeClient) async {
        do {
            _ = try await client.listArtifacts()
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

/// True for image/* MIME types that `AsyncImage` can render.
func isImageArtifact(_ mime: String) -> Bool {
    mime.lowercased().hasPrefix("image/")
}

private func formatBytes(_ bytes: UInt64) -> String {
    if bytes < 1024 { return "\(bytes) B" }
    if bytes < 1024 * 1024 { return String(format: "%.1f KB", Double(bytes) / 1024.0) }
    return String(format: "%.1f MB", Double(bytes) / (1024.0 * 1024.0))
}

private struct ArtifactCard: View {
    let meta: ArtifactMeta
    let url: URL?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if isImageArtifact(meta.mimeType) {
                AsyncImage(url: url, transaction: Transaction(animation: .easeOut(duration: 0.2))) { phase in
                    switch phase {
                    case .success(let image):
                        image.resizable().scaledToFill()
                    case .failure:
                        cardPlaceholder(systemImage: "exclamationmark.triangle")
                    default:
                        cardPlaceholder(systemImage: "photo")
                    }
                }
                .frame(height: 120)
                .frame(maxWidth: .infinity)
                .clipShape(RoundedRectangle(cornerRadius: 8))
            } else {
                cardPlaceholder(systemImage: "doc.fill")
                    .frame(height: 120)
                    .frame(maxWidth: .infinity)
            }
            Text(meta.filename)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(InspectorPalette.primary)
                .lineLimit(1)
            HStack(spacing: 6) {
                Text(meta.mimeType)
                    .font(.system(size: 10.5))
                    .foregroundStyle(InspectorPalette.secondary)
                    .lineLimit(1)
                Spacer(minLength: 0)
                Text(formatBytes(meta.sizeBytes))
                    .font(.system(size: 10.5).monospacedDigit())
                    .foregroundStyle(InspectorPalette.muted)
            }
        }
        .padding(8)
        .background(InspectorPalette.surface, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(InspectorPalette.border))
    }

    private func cardPlaceholder(systemImage: String) -> some View {
        Image(systemName: systemImage)
            .font(.system(size: 18))
            .foregroundStyle(InspectorPalette.muted)
            .frame(maxWidth: .infinity, minHeight: 120)
            .background(InspectorPalette.surfaceHover, in: RoundedRectangle(cornerRadius: 8))
    }
}

/// Full-size preview plus SHA-256 and byte size metadata.
public struct ArtifactDetailSheet: View {
    public let meta: ArtifactMeta
    public let url: URL?
    @Environment(\.dismiss) private var dismiss

    public init(meta: ArtifactMeta, url: URL?) {
        self.meta = meta
        self.url = url
    }

    public var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(meta.filename)
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(InspectorPalette.primary)
                        Text(meta.mimeType)
                            .font(.system(size: 11.5))
                            .foregroundStyle(InspectorPalette.muted)
                    }
                    Spacer()
                    Button("Done") { dismiss() }
                        .buttonStyle(InspectorSecondaryButton())
                }

                if isImageArtifact(meta.mimeType) {
                    AuthenticatedAsyncImage(url: url, height: 480)
                } else {
                    Label("No inline preview", systemImage: "doc")
                        .font(.system(size: 12))
                        .foregroundStyle(InspectorPalette.muted)
                        .frame(maxWidth: .infinity, minHeight: 120)
                        .background(InspectorPalette.surface, in: RoundedRectangle(cornerRadius: 8))
                }

                VStack(alignment: .leading, spacing: 6) {
                    metaRow("SHA-256", value: meta.sha256)
                    metaRow("Size", value: "\(formatBytes(meta.sizeBytes)) (\(meta.sizeBytes) bytes)")
                    if let runId = meta.runId, !runId.isEmpty {
                        metaRow("Run", value: runId)
                    }
                    metaRow("Created", value: meta.createdAt)
                }
                .textSelection(.enabled)
            }
            .padding(20)
        }
        .background(InspectorPalette.sidebar)
        .preferredColorScheme(.dark)
    }

    private func metaRow(_ label: String, value: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Text(label)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(InspectorPalette.muted)
                .frame(width: 64, alignment: .leading)
            Text(value)
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(InspectorPalette.secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}
