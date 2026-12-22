import Foundation
import Synchronization
import MatrixRustSDK

/// Initialise the Rust runtime once in every build. Even the SDK's informational
/// diagnostics can include account and room identifiers, so only a debug build
/// may route them to the system log.
///
/// The caller cannot raise the level or add log packs.
public enum SDKLogging {
    private static let started = Mutex(false)

    static var configuration: TracingConfiguration {
        #if DEBUG
        let level = LogLevel.info
        let systemLog = true
        // The FFI keeps more verbose per-target defaults even at info. It appends
        // extraTargets at the requested level last. Recheck these on SDK upgrades.
        let targets = ["matrix_sdk::client", "matrix_sdk_crypto", "matrix_sdk_crypto::olm::account",
                       "matrix_sdk::authentication::oauth", "matrix_sdk::http_client"]
        #else
        let level = LogLevel.error
        let systemLog = false
        let targets: [String] = []
        #endif
        return TracingConfiguration(logLevel: level, traceLogPacks: [], extraTargets: targets,
                                    writeToStdoutOrSystem: systemLog, writeToFiles: nil, sentryConfig: nil)
    }

    public static func start() {
        let shouldStart = started.withLock { started -> Bool in
            guard !started else { return false }
            started = true
            return true
        }
        guard shouldStart else { return }

        // Throws only if the platform was already initialised, which the flag above
        // already prevents; there is nothing useful to do about it either way.
        try? initPlatform(config: configuration, useLightweightTokioRuntime: false)
    }
}
