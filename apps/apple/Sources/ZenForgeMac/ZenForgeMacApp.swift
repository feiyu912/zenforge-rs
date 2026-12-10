import AppKit
import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

let sharedTokenStore = KeychainTokenStore()

@MainActor
final class ZenForgeAppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        DispatchQueue.main.async {
            NSApp.windows.first?.makeKeyAndOrderFront(nil)
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}

@MainActor
private func makeInitialClient() -> ZenForgeClient {
    ServerSettings.makeClient(ServerSettings.resolvedURLString(), tokenStore: sharedTokenStore)
        ?? ZenForgeClient(baseURL: URL(string: ServerSettings.defaultURL)!, tokenStore: sharedTokenStore)
}

@main
struct ZenForgeMacApp: App {
    @NSApplicationDelegateAdaptor(ZenForgeAppDelegate.self) private var appDelegate
    @State private var client = makeInitialClient()
    @State private var themeManager = ThemeManager()

    var body: some Scene {
        WindowGroup("ZenForge") {
            MacRootView(client: client)
                .environment(themeManager)
                .preferredColorScheme(themeManager.theme.colorScheme)
                .frame(minWidth: 980, minHeight: 640)
                .task { await initialConnect() }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1280, height: 820)
    }

    private func initialConnect() async {
        client.connect()
        _ = try? await client.listApprovals()
        _ = try? await client.fetchRuntimeConfig()
        _ = try? await client.listRuns()
        _ = try? await client.listBots()
        _ = try? await client.listDevices()
        _ = try? await client.listTeams()
        _ = try? await client.listArtifacts()
        _ = try? await client.fetchComputerStatus()
        _ = try? await client.listSkills()
        _ = try? await client.listMcpServers()
    }
}
