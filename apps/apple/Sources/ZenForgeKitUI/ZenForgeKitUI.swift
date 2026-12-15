import SwiftUI
import ZenForgeKit

// Shared SwiftUI building blocks so the macOS and iOS apps render the same
// thread, approval, and status UI from one implementation.

// MARK: - Environment

private struct ZenForgeClientKey: EnvironmentKey {
    static let defaultValue: ZenForgeClient? = nil
}

public extension EnvironmentValues {
    /// The active client, or `nil` in previews.
    var zenforge: ZenForgeClient? {
        get { self[ZenForgeClientKey.self] }
        set { self[ZenForgeClientKey.self] = newValue }
    }
}

// MARK: - Activity

/// One flat event row grouped for the thread UI.
public struct ActivityItem: Identifiable, Hashable, Sendable {
    public enum Kind: Hashable, Sendable { case reasoning, tool }
    public let id: String
    public let kind: Kind
    public let title: String
    public let detail: String?
    public let isError: Bool
}

/// Pairs tool calls with their results and flattens other notable events.
public func activityItems(from events: [EventRecord]) -> [ActivityItem] {
    var items: [ActivityItem] = []
    var order: [String] = []
    var labels: [String: String] = [:]
    var results: [String: EventRecord] = [:]

    for record in events {
        switch record.type {
        case "tool_call":
            let key = record.callId ?? "call-\(record.seq)"
            if labels[key] == nil { order.append(key) }
            labels[key] = record.toolName ?? "tool"
        case "tool_result":
            results[record.callId ?? "call-\(record.seq)"] = record
        case "model_delta", "model_response", "model_request", "run_started", "run_completed":
            break
        default:
            items.append(ActivityItem(
                id: "ev-\(record.seq)",
                kind: .reasoning,
                title: record.type,
                detail: trim(record.output ?? record.content ?? record.error),
                isError: record.isError || record.type == "run_failed"
            ))
        }
    }

    for key in order {
        let result = results[key]
        let output = result.flatMap { $0.output ?? $0.error }
        items.append(ActivityItem(
            id: "tool-\(key)",
            kind: .tool,
            title: labels[key] ?? "tool",
            detail: trim(output),
            isError: result?.isError ?? false
        ))
    }
    return items
}

private func trim(_ text: String?) -> String? {
    guard let text, !text.isEmpty else { return nil }
    return text.count > 600 ? String(text.prefix(600)) + "…" : text
}

/// Re-reads the live stream whenever its event count changes.
public struct LiveObserver<Content: View>: View {
    public let live: ZenForgeClient.LiveRun?
    @ViewBuilder public var content: (_ live: ZenForgeClient.LiveRun) -> Content

    public init(live: ZenForgeClient.LiveRun?, @ViewBuilder content: @escaping (_ live: ZenForgeClient.LiveRun) -> Content) {
        self.live = live
        self.content = content
    }

    public var body: some View {
        Group {
            if let live, !live.events.isEmpty {
                content(live)
            } else {
                EmptyView()
            }
        }
        .id(live?.events.count ?? 0)
    }
}

// MARK: - Views

/// `AsyncImage` for artifact URLs (which already carry `?token=`).
public struct AuthenticatedAsyncImage: View {
    public let url: URL?
    public var height: CGFloat

    public init(url: URL?, height: CGFloat = 220) {
        self.url = url
        self.height = height
    }

    public var body: some View {
        AsyncImage(url: url, transaction: Transaction(animation: .easeOut(duration: 0.2))) { phase in
            switch phase {
            case .success(let image):
                image.resizable().scaledToFit()
                    .frame(maxHeight: height)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
            case .failure:
                placeholder {
                    Label("Image unavailable", systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.secondary)
                }
            default:
                placeholder { ProgressView().controlSize(.small) }
            }
        }
    }

    private func placeholder<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        content()
            .frame(maxWidth: .infinity, minHeight: 80)
            .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 8))
    }
}

public struct ApprovalBanner: View {
    public let approval: ApprovalRequest

    public init(approval: ApprovalRequest) {
        self.approval = approval
    }

    public var body: some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: "hand.raised.fill")
                .foregroundStyle(.orange)
                .font(.title3)
            VStack(alignment: .leading, spacing: 2) {
                Text(approval.kindType.isEmpty ? "Approval required" : approval.kindType)
                    .font(.headline)
                Text(approval.reason)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
            }
            Spacer(minLength: 0)
            Text("run \(approval.runId.prefix(8))")
                .font(.caption.monospaced())
                .foregroundStyle(.tertiary)
        }
        .padding(12)
        .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(.orange.opacity(0.35)))
    }
}

public struct StatusDot: View {
    public let connected: Bool

    public init(connected: Bool) {
        self.connected = connected
    }

    public var body: some View {
        Circle()
            .fill(connected ? Color.green : Color.secondary)
            .frame(width: 8, height: 8)
            .shadow(color: connected ? .green.opacity(0.6) : .clear, radius: 4)
    }
}

public struct StreamingDots: View {
    @State private var phase = 0

    public init() {}

    public var body: some View {
        HStack(spacing: 4) {
            ForEach(0..<3) { index in
                Circle()
                    .fill(.secondary)
                    .frame(width: 5, height: 5)
                    .opacity(phase == index ? 1 : 0.3)
            }
        }
        .task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(400))
                phase = (phase + 1) % 3
            }
        }
    }
}

public struct ActivityItemRow: View {
    public let item: ActivityItem
    @State private var expanded = false

    public init(item: ActivityItem) {
        self.item = item
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.snappy(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: icon)
                        .foregroundStyle(item.isError ? .red : .secondary)
                    Text(item.title)
                        .font(.caption.weight(.semibold).monospaced())
                        .foregroundStyle(.secondary)
                    if item.detail != nil {
                        Image(systemName: expanded ? "chevron.down" : "chevron.right")
                            .font(.caption2)
                            .foregroundStyle(.tertiary)
                    }
                    Spacer(minLength: 0)
                }
            }
            .buttonStyle(.plain)

            if expanded, let detail = item.detail {
                Text(detail)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 6))
            }
        }
    }

    private var icon: String {
        switch item.kind {
        case .tool: return item.isError ? "xmark.octagon" : "wrench.and.screwdriver"
        case .reasoning: return "sparkles"
        }
    }
}

public struct MessageBubble: View {
    public let role: String
    public let content: String
    public let images: [ArtifactImageRef]
    public let artifactURL: (String) -> URL?

    public init(
        role: String,
        content: String,
        images: [ArtifactImageRef],
        artifactURL: @escaping (String) -> URL?
    ) {
        self.role = role
        self.content = content
        self.images = images
        self.artifactURL = artifactURL
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: role == "user" ? "person.fill" : "cpu")
                    .font(.caption2)
                Text(role == "user" ? "You" : "Assistant")
                    .font(.caption.weight(.semibold))
            }
            .foregroundStyle(.tertiary)

            Text(content)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)

            ForEach(images) { ref in
                AuthenticatedAsyncImage(url: artifactURL(ref.id))
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            role == "user" ? AnyShapeStyle(Color.accentColor.opacity(0.16)) : AnyShapeStyle(.quaternary.opacity(0.45)),
            in: RoundedRectangle(cornerRadius: 12)
        )
    }
}
