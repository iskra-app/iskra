import Foundation
import IskraDesign
import SwiftUI
#if os(macOS)
import AppKit
#endif

extension Bundle {
    static var module: Bundle { .main }
}

@main
struct IskraXApp: App {
    #if os(iOS)
    @UIApplicationDelegateAdaptor(IskraXPushDelegate.self) private var pushDelegate
    #endif

    init() {
        #if os(macOS)
        Relaunch.waitForPredecessor()
        #endif
        #if DEBUG
        if CommandLine.arguments.contains("--verify-storage") {
            do {
                try IskraXStandaloneStorageProbe.run()
                print("Iskra X: private app storage and Keychain verified")
                exit(0)
            } catch {
                print("Iskra X: private storage verification failed")
                exit(1)
            }
        }
        if IskraXGroupProbe.wasRequested {
            IskraXGroupProbe.runAndExit()
        }
        #if os(macOS)
        if IskraXPlatformExchangeProbe.wasRequested {
            IskraXPlatformExchangeProbe.runAndExit()
        }
        #endif
        if CommandLine.arguments.contains("--probe-iskra-x-attachments") {
            IskraXAttachmentProbe.runAndExit()
        }
        #if !targetEnvironment(simulator)
        if IskraXVaultCaptureProbe.wasRequested {
            IskraXVaultCaptureProbe.runAndExit()
        }
        #endif
        if CommandLine.arguments.contains("--probe-iskra-x-view-once-image") {
            IskraXViewOnceProbe.runAndExit()
        }
        #if !targetEnvironment(simulator)
        if IskraXVideoNoteWriterProbe.wasRequested {
            IskraXVideoNoteWriterProbe.runAndExit()
        }
        #endif
        if IskraXSpeechProbe.wasRequested {
            IskraXSpeechProbe.runAndExit()
        }
        #endif
    }

    var body: some Scene {
        WindowGroup {
            #if DEBUG && targetEnvironment(simulator)
            if IskraXNotificationProbe.wasRequested {
                Color.clear.task { await IskraXNotificationProbe.run() }
            } else if IskraXVaultCaptureProbe.wasRequested {
                Color.clear.task { await IskraXVaultCaptureProbe.runInScene() }
            } else if IskraXVideoNoteWriterProbe.wasRequested {
                Color.clear.task { await IskraXVideoNoteWriterProbe.runInScene() }
            } else if IskraXInvitationVisualProbe.wasRequested { IskraXInvitationVisualProbe() }
            else { initialView }
            #else
            initialView
            #endif
        }
    }

    @ViewBuilder private var initialView: some View {
        #if os(iOS) && !targetEnvironment(simulator)
        if IskraXPushRegistration.probeRequested {
            Color.clear.task { await IskraXPushRegistration.shared.runProbe() }
        } else if IskraXDeliveryCheck.requested {
            Color.clear.task { await IskraXDeliveryCheck.run() }
        } else {
            normalView
        }
        #else
        normalView
        #endif
    }

    @ViewBuilder private var normalView: some View {
        #if DEBUG
        if CommandLine.arguments.contains("--iskra-x-speech-lab") { IskraXSpeechLab() }
        else { IskraXRoot() }
        #else
        IskraXRoot()
        #endif
    }
}

private struct IskraXRoot: View {
    @Environment(\.scenePhase) private var phase
    @AppStorage(AccentTheme.storageKey) private var accent: AccentTheme = .default
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @AppStorage(AppLanguage.key) private var language = ""
    @State private var appLock = AppLock(defaults: .standard)
    @State private var accountViewID = UUID()

    var body: some View {
        let emergency = IskraXEmergencyPresentation.shared
        IskraXAccountView()
            .messageMenuLayer()
            .chatPeekLayer()
            .id(accountViewID)
            .accessibilityIdentifier("IskraX.home")
            .tint(.primary)
            .interfaceWash()
            .environment(\.accent, accent)
            .environment(\.locale, language.isEmpty ? .current : AppLanguage.locale)
            .environment(\.appLock, appLock)
            .preferredColorScheme(appearance.colorScheme)
            .lockShield(
                appLock: appLock,
                phase: phase,
                accent: accent,
                colorScheme: appearance.colorScheme,
                emergencyPIN: emergency.pinAction,
                recoveryOnly: emergency.erasingLocalData
            )
            .onReceive(NotificationCenter.default.publisher(for: IskraXAccountClient.localDataReset)) { _ in
                emergency.pinAction = nil
                emergency.erasingLocalData = false
                appLock = AppLock(defaults: .standard)
                WallpaperStore.shared.forget()
                accountViewID = UUID()
            }
            .onChange(of: phase) { _, phase in
                switch phase {
                case .background: appLock.enteredBackground()
                case .active:
                    appLock.enteredForeground()
                    #if os(iOS)
                    Task { await IskraXPushRegistration.shared.refreshPermission() }
                    #endif
                default: break
                }
            }
            #if os(macOS)
            .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
                appLock.enteredBackground()
            }
            .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
                appLock.enteredForeground()
            }
            #endif
    }
}
