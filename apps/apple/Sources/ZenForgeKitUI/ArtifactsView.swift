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
                ContentUnavailableView("Not Connected", systemImage: "photo.on.rectangle")
            }
        }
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
            ContentUnavailableView {
                Label("No Artifacts Yet", systemImage: "photo.on.rectangle")
            } description: {
                Text("Screenshots and generated files show up here.")
            } actions: {
                Button("Refresh") { Task { await refresh(client) } }
            }
        } else {
            ScrollView {
                if let errorMessage {
                    Label(errorMessage, systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.red)
                        .padding(.horizontal)
                }
                LazyVGrid(columns: columns, spacing: 12) {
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
                .padding(16)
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
                .font(.caption.weight(.semibold))
                .lineLimit(1)
            HStack(spacing: 6) {
                Text(meta.mimeType).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                Spacer(minLength: 0)
                Text(formatBytes(meta.sizeBytes)).font(.caption2.monospacedDigit()).foregroundStyle(.tertiary)
            }
        }
        .padding(10)
        .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(.quaternary.opacity(0.6)))
    }

    private func cardPlaceholder(systemImage: String) -> some View {
        Image(systemName: systemImage)
            .font(.title2)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, minHeight: 120)
            .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 8))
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
                        Text(meta.filename).font(.title3.bold())
                        Text(meta.mimeType).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Done") { dismiss() }
                }

                if isImageArtifact(meta.mimeType) {
                    AuthenticatedAsyncImage(url: url, height: 480)
                } else {
                    Label("No inline preview", systemImage: "doc")
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 120)
                        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 8))
                }

                VStack(alignment: .leading, spacing: 6) {
                    LabeledContent("SHA-256", value: meta.sha256)
                    LabeledContent("Size", value: "\(formatBytes(meta.sizeBytes)) (\(meta.sizeBytes) bytes)")
                    if let runId = meta.runId, !runId.isEmpty {
                        LabeledContent("Run", value: runId)
                    }
                    LabeledContent("Created", value: meta.createdAt)
                }
                .font(.caption.monospaced())
                .textSelection(.enabled)
            }
            .padding(20)
        }
    }
}
