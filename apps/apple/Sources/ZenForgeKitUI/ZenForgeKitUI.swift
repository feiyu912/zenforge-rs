import SwiftUI
import ZenForgeKit

// Shared SwiftUI building blocks so the macOS and iOS apps render the same
// thread, approval, and status UI from one implementation.

// MARK: - Dark palette

/// Shared dark tokens for the inspector-hosted views (kept in sync with the
/// Mac app's `Theme` so shared views blend into the Antigravity surface).
public enum InspectorPalette {
    public static let canvas = Color(red: 0.020, green: 0.020, blue: 0.027)
    public static let sidebar = Color(red: 0.067, green: 0.071, blue: 0.086)
    public static let surface = Color(red: 0.086, green: 0.094, blue: 0.122)
    public static let surfaceHover = Color(red: 0.114, green: 0.125, blue: 0.165)
    public static let border = Color(red: 0.133, green: 0.145, blue: 0.188)
    public static let borderSubtle = Color(red: 0.102, green: 0.110, blue: 0.141)
    public static let primary = Color(red: 0.910, green: 0.918, blue: 0.941)
    public static let secondary = Color(red: 0.604, green: 0.627, blue: 0.682)
    public static let muted = Color(red: 0.384, green: 0.404, blue: 0.463)
    public static let accentBlue = Color(red: 0.310, green: 0.557, blue: 0.969)
    public static let danger = Color(red: 1.0, green: 0.27, blue: 0.23)
    public static let success = Color(red: 0.20, green: 0.78, blue: 0.35)
    public static let warn = Color(red: 1.0, green: 0.69, blue: 0.13)
}

/// White pill primary button for inspector sheets/views.
public struct InspectorPrimaryButton: ButtonStyle {
    public init() {}
    public func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12, weight: .medium))
            .foregroundStyle(Color.black)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(Color.white.opacity(configuration.isPressed ? 0.78 : 1), in: RoundedRectangle(cornerRadius: 7))
    }
}

/// Outlined dark secondary button for inspector sheets/views.
public struct InspectorSecondaryButton: ButtonStyle {
    public init() {}
    public func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 12))
            .foregroundStyle(InspectorPalette.primary)
            .padding(.horizontal, 12)
            .frame(height: 28)
            .background(
                (configuration.isPressed ? InspectorPalette.surfaceHover : InspectorPalette.surface),
                in: RoundedRectangle(cornerRadius: 7)
            )
            .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(InspectorPalette.border))
    }
}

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
                    .clipShape(RoundedRectangle(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color(red: 0.13, green: 0.15, blue: 0.19)))
            case .failure:
                placeholder {
                    Label("Image unavailable", systemImage: "exclamationmark.triangle")
                        .foregroundStyle(Color(red: 0.60, green: 0.63, blue: 0.68))
                }
            default:
                placeholder { ProgressView().controlSize(.small) }
            }
        }
    }

    private func placeholder<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        content()
            .font(.system(size: 12))
            .frame(maxWidth: .infinity, minHeight: 80)
            .background(Color(red: 0.086, green: 0.094, blue: 0.122), in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color(red: 0.13, green: 0.15, blue: 0.19)))
    }
}

public struct ApprovalBanner: View {
    public let approval: ApprovalRequest

    public init(approval: ApprovalRequest) {
        self.approval = approval
    }

    public var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: "hand.raised.fill")
                .foregroundStyle(Color(red: 1, green: 0.69, blue: 0.13))
                .font(.system(size: 14, weight: .medium))
            VStack(alignment: .leading, spacing: 3) {
                Text(approval.kindType.isEmpty ? "Approval required" : approval.kindType)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Color(red: 0.91, green: 0.92, blue: 0.94))
                Text(approval.reason)
                    .font(.system(size: 12))
                    .foregroundStyle(Color(red: 0.60, green: 0.63, blue: 0.68))
                    .lineLimit(3)
            }
            Spacer(minLength: 0)
            Text(approval.runId.prefix(8))
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(Color(red: 0.38, green: 0.40, blue: 0.46))
        }
        .padding(10)
        .background(Color(red: 1, green: 0.69, blue: 0.13).opacity(0.10), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color(red: 1, green: 0.69, blue: 0.13).opacity(0.28)))
    }
}

public struct StatusDot: View {
    public let connected: Bool

    public init(connected: Bool) {
        self.connected = connected
    }

    public var body: some View {
        Circle()
            .fill(connected ? Color(red: 0.20, green: 0.78, blue: 0.35) : Color(red: 0.38, green: 0.40, blue: 0.46))
            .frame(width: 6, height: 6)
            .shadow(color: connected ? Color(red: 0.20, green: 0.78, blue: 0.35).opacity(0.5) : .clear, radius: 3)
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
