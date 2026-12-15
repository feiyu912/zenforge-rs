# ZenForge Apple 应用 / ZenForge Apple Apps

原生 macOS 与 iPhone 应用，共用 `ZenForgeKit`（网络、模型、配对、Keychain 全部复用）。
Native macOS and iPhone apps that share 100% of `ZenForgeKit` (networking, models, pairing, Keychain).

```
apps/apple/
├── Package.swift            # Swift package: ZenForgeKit (library) + ZenForgeMac (executable)
├── Sources/
│   ├── ZenForgeKit/         # 共享核心 / shared core (REST + WebSocket client, DTOs)
│   ├── ZenForgeKitUI/       # 共享 SwiftUI 组件 / shared SwiftUI views (thread, approvals, status)
│   └── ZenForgeMac/         # macOS 桌面端 / macOS app
├── iOS/                     # iPhone 端入口 + 视图 / iOS entry + views
├── project.yml              # XcodeGen 工程定义 / XcodeGen spec
├── tools/test_runner.swift  # 无 XCTest 的测试脚本 / XCTest-free test runner
└── Tests/ZenForgeKitTests/  # XCTest（需完整 Xcode / XCTest）
```

两端都连接本机的 `zf-server`（默认 `http://127.0.0.1:8787`）。
Both apps talk to a local `zf-server` (default `http://127.0.0.1:8787`).

---

## 前置要求 / Prerequisites

1. 启动 `zf-server`（在仓库根目录运行，详见项目主 README）：
   ```bash
   cargo run -p zf-server        # 监听 127.0.0.1:8787
   ```
2. **完整 Xcode**（不是只有 Command Line Tools）。SwiftUI 的 `@State` 等宏依赖
   Xcode 自带的 `libSwiftUIMacros.dylib`，Command Line Tools 不含插件，编译会报
   `external macro implementation ... not found`。
   **Full Xcode** is required (not just Command Line Tools): the SwiftUI macro plugin
   (`libSwiftUIMacros.dylib`) ships only inside Xcode.
   ```bash
   xcode-select -p   # 需要指向 /Applications/Xcode.app/Contents/Developer
   ```
   若未指向 Xcode，可临时用于命令：`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer <command>`。
   首次使用需同意许可：`sudo xcodebuild -license accept`。

---

## (a) 直接运行 macOS 应用 / Run the macOS app directly

用 SwiftPM 构建并运行（无需打开 Xcode）：

```bash
cd apps/apple
swift build --product ZenForgeMac
swift run ZenForgeMac
```

- 应用启动后自动连接 `http://127.0.0.1:8787`；如需改地址，进入
  **Settings & Pairing → Server → Save**（保存到 `UserDefaults`，下次启动生效）。
- 左侧栏：新建对话、按工作区分组的 run 列表、Bots、Approvals（红色未读计数）、Settings。
- 主区：顶部状态栏（WS 连接点、活跃模型、流式时 Cancel）、实时审批横幅、
  流式对话（可折叠工具事件、内联 `[artifact:image …]` 图片预览）、多行输入框。

```bash
# 仅类型检查（不运行）：
swift build --product ZenForgeMac
```

> 运行测试（与 Part 1 相同的方式）：
> ```bash
> swiftc -swift-version 6 -parse-as-library Sources/ZenForgeKit/*.swift tools/test_runner.swift -o /tmp/zf-tests && /tmp/zf-tests
> # 或：swift test （需完整 Xcode 提供的 XCTest）
> ```

---

## (b) 用自己的 Apple ID 免费装到 iPhone / Free Apple ID install (USB or Wi-Fi)

**不需要 $99 开发者账号。** 免费 Apple ID 即可把 app 装到自己的 iPhone 上，
证书 7 天过期，到期后重新运行一次即可。
**No $99 fee required.** A free Apple ID is enough to install on your own iPhone;
the profile expires after 7 days — just re-run to reinstall.

1. 同意 Xcode 许可（只需一次）：
   ```bash
   sudo xcodebuild -license accept
   ```
2. 生成 Xcode 工程并打开：
   ```bash
   brew install xcodegen          # 或 mint run yonaskolb/XcodeGen
   cd apps/apple && xcodegen generate
   open ZenForge.xcodeproj
   ```
3. 在 Xcode 中选择 `ZenForgeiOS` scheme → **Signing & Capabilities** →
   Team 选择你的 Apple ID 个人团队（*Add an Account…* 登录用别名邮箱即可），
   Bundle Identifier 改成一个唯一值（如 `com.yourname.zenforge`）。
4. iPhone 连接方式：
   - **USB**：数据线连接 iPhone，在 iPhone 上「信任此电脑」，Xcode 顶部设备选择该 iPhone，`⌘R` 运行。
   - **Wi-Fi**：Xcode → **Window ▸ Devices and Simulators** 勾选 **Connect via network**，
     之后同网段下可无数据线运行。
5. 首次安装后，iPhone 上 **设置 ▸ 通用 ▸ VPN 与设备管理 ▸ 你的开发者证书 ▸ 信任**。
6. 手机上打开 app → 输入 **服务器地址**（Mac 的局域网 IP，如 `http://192.168.1.10:8787`）
   和 Mac 端 **Settings & Pairing → Start Pairing** 显示的 **6 位配对码** → Pair。
   Token 存入 Keychain。

> 提示：iPhone 与 Mac 需在同一局域网；`zf-server` 需监听 `0.0.0.0` 或对应网卡，
> 且 macOS 防火墙放行。iOS 访问局域网 `http://` 时首次会弹出「本地网络」权限，允许即可。

---

## (c) TestFlight（可选）/ TestFlight (optional)

TestFlight 需要 **付费 Apple Developer Program（$99/年）**。适合分发给其他测试者：

1. 在 [App Store Connect](https://appstoreconnect.apple.com) 注册 App（对应 Bundle ID）。
2. Xcode 中设置付费团队的 **Signing**，选择 **Any iOS Device** → **Product ▸ Archive**。
3. Organizer 中 **Distribute App ▸ App Store Connect ▸ Upload**。
4. App Store Connect → TestFlight 添加内部/外部测试员。
5. 自用或个人测试，完全可直接用 (b) 的免费方式，无需 TestFlight。

---

## 故障排查 / Troubleshooting

- `external macro implementation type 'SwiftUIMacros.StateMacro' could not be found`
  → 当前工具链是 Command Line Tools。安装完整 Xcode 并 `sudo xcode-select -s /Applications/Xcode.app/Contents/Developer`。
- `You have not agreed to the Xcode license` → `sudo xcodebuild -license accept`。
- iPhone 显示 *Offline* → 检查服务器 URL、局域网连通性、防火墙、`zf-server` 绑定地址。
- 图片 401 / 加载失败 → 确保手机端已配对（`?token=` 由 client 自动附加）。
- `swift build` 产物在 `apps/apple/.build/`，已被 `.gitignore` 忽略，不会提交。
