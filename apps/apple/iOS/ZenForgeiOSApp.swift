import SwiftUI
import ZenForgeKit
import ZenForgeKitUI

let sharedTokenStore = KeychainTokenStore(
    service: "com.zenforge.apple.iphone.device",
    account: "zf_device_token"
)

@main
struct ZenForgeiOSApp: App {
    var body: some Scene {
        WindowGroup {
            MobileRootView(tokenStore: sharedTokenStore)
                .preferredColorScheme(.dark)
        }
    }
}
