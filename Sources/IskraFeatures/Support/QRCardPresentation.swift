import IskraDesign
import SwiftUI
#if os(iOS)
import CoreMotion
#endif

struct ProfileQRCodeSheet<Face: View>: View {
    let name: String
    let subtitle: String
    let payload: String
    @ViewBuilder let face: Face

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            VStack(spacing: Theme.Spacing.generous) {
                Spacer(minLength: 0)
                SpinningCard {
                    QRCardFront(name: name, subtitle: subtitle, payload: payload, face: face, holo: $0)
                } back: {
                    QRCardBack(holo: $0)
                }
                Spacer(minLength: 0)
                if let rendered = renderQRCodeCard(name: name, subtitle: subtitle, payload: payload, face: { face }) {
                    let card = Image(decorative: rendered, scale: 3)
                    ShareLink(item: card, preview: SharePreview(name, image: card)) {
                        Label(String(app: Strings.Profile.share), systemImage: "square.and.arrow.up")
                    }
                    .buttonStyle(.glassAction)
                }
            }
            .padding(Theme.Spacing.generous)
            .frame(maxWidth: .infinity)
            .navigationTitle(Text(Strings.QR.title))
            .toolbarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .leaving) { dismiss() } label: {
                        Label(String(app: Strings.Recovery.close), systemImage: "xmark")
                            .labelStyle(.iconOnly)
                    }
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: Theme.Size.qrCardWidth + Theme.Spacing.generous * 4,
               minHeight: Theme.Size.qrCardWidth * 2)
        #endif
    }
}

@MainActor
func renderQRCodeCard<Face: View>(name: String, subtitle: String, payload: String,
                                  holo: Holo = .resting, @ViewBuilder face: () -> Face) -> CGImage? {
    let renderer = ImageRenderer(content: QRCardFront(name: name, subtitle: subtitle, payload: payload,
                                                      face: face(), holo: holo))
    renderer.scale = 3
    renderer.isOpaque = false
    return renderer.cgImage
}

/// How much rainbow there is on the card and where its colours stand — worked out from the card's
/// angle by `SpinningCard`, fixed for the picture that is shared.
struct Holo {
    var phase: Double
    var strength: Double

    /// Face on and still: the watermark only just there.
    static let resting = Holo(phase: 0, strength: 0.3)
}

/// The face of the card: who it is, the code, and the address under it.
private struct QRCardFront<Face: View>: View {
    let name: String
    let subtitle: String
    let payload: String
    let face: Face
    let holo: Holo

    var body: some View {
        VStack(spacing: Theme.Spacing.normal) {
            face

            Text(name)
                .font(.title2.weight(.semibold))
                .lineLimit(2)
                .multilineTextAlignment(.center)

            // No plate of its own: the rainbow runs under the code as well. `QRCardTests` holds
            // that a camera still reads it with the rainbow at its brightest.
            QRCodeImage(text: payload, plate: false)

            Text(verbatim: subtitle)
                .font(.callout)
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .multilineTextAlignment(.center)
        }
        .foregroundStyle(.black)
        // The code brings its own margin inside its plate, so the sides take less than the ends.
        .padding(.horizontal, Theme.Spacing.close)
        .padding(.vertical, Theme.Spacing.generous)
        .frame(width: Theme.Size.qrCardWidth)
        .background { QRCardGround(holo: holo) }
        .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.qrCard, style: .continuous))
        .environment(\.colorScheme, .light)
    }
}

/// The back: the spark, flat and in outline, grey on the same white — a mark on the back of a
/// card, quieter than anything on its face. Larger than the card and off to the left, so the card's
/// edges cut it: printed across the card, not set in the middle of it.
struct QRCardBack: View {
    let holo: Holo

    var body: some View {
        QRCardGround(holo: holo)
            .overlay {
                SparkGlyph()
                    .stroke(Color(white: 0.6), lineWidth: 3)
                    .frame(width: Theme.Size.qrCardSpark, height: Theme.Size.qrCardSpark)
                    .offset(x: -Theme.Size.qrCardSparkShift)
            }
            .clipShape(RoundedRectangle(cornerRadius: Theme.Radius.qrCard, style: .continuous))
    }
}

/// The white with the rainbow in it, the same on both sides.
private struct QRCardGround: View {
    let holo: Holo

    var body: some View {
        Color.white
            .overlay { HoloWatermark(phase: holo.phase, strength: holo.strength) }
    }
}

/// The card in the hand: on a phone it holds its place in the air as the phone turns — turn the
/// phone right and the card turns left — and on a Mac, or anywhere without the sensor, it sways a
/// little on its own. It turns under a finger and comes to rest face on, front or back, whichever
/// it was let go nearer to. A tap turns it over.
///
/// The angle is an animatable value of `TurnedCard` and the sway or the phone's turn is not, so a
/// spring back to rest and either of those can run at once without one cancelling the other. While
/// a finger has the card, the phone's turn is not followed; it comes back a moment after the card
/// has settled, measured from wherever the phone is then, and eases in from nothing as the sway
/// does — so the card never jumps. With Reduce Motion on, there is neither: the root's
/// `respectsReduceMotion` only takes the animation out of a transaction, and a `TimelineView`
/// would go on turning the card regardless.
private struct SpinningCard<Front: View, Back: View>: View {
    @ViewBuilder let front: (Holo) -> Front
    @ViewBuilder let back: (Holo) -> Back

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Where the card rests, in degrees about the vertical: a multiple of 180.
    @State private var yaw: Double = 0
    @State private var dragYaw: Double = 0
    @State private var pitch: Double = 0
    @State private var isDragging = false
    /// When the sway last started, so that it starts from zero — and, on a phone, when the card was
    /// last let go, which is what the phone's turn waits out before it is followed again.
    @State private var swayStart = Date()
    /// The first time the phone's turn is followed it is not waited for: there is nothing to wait out.
    @State private var settledOnce = false
    #if os(iOS)
    @State private var motion = CardMotion()
    #endif

    var body: some View {
        TimelineView(.animation(paused: isDragging || reduceMotion)) { context in
            let drift = swaying ? drift(at: context.date) : (yaw: 0, pitch: 0)
            TurnedCard(yaw: yaw + dragYaw, pitch: pitch,
                       swayYaw: drift.yaw, swayPitch: drift.pitch,
                       front: front, back: back)
        }
        .contentShape(Rectangle())
        .gesture(drag)
        .onTapGesture {
            letGo()
            withAnimation(settle) { yaw += 180 }
        }
        #if os(iOS)
        .onAppear { if !reduceMotion { motion.start() } }
        .onDisappear { motion.stop() }
        .onChange(of: reduceMotion) { _, reduced in reduced ? motion.stop() : motion.start() }
        #endif
    }

    private var swaying: Bool { !isDragging && !reduceMotion }

    private var settle: Animation? {
        reduceMotion ? nil : .spring(duration: 0.7, bounce: 0.3)
    }

    /// What turns the card besides a finger: the phone's own turn where there is a sensor to tell
    /// it, the sway where there is not.
    private func drift(at now: Date) -> (yaw: Double, pitch: Double) {
        #if os(iOS)
        if motion.isAvailable {
            let since = settledOnce ? now.timeIntervalSince(swayStart) - Self.motionPause : 1
            guard since > 0 else { return (0, 0) }
            let turn = motion.turn()
            let ease = min(1, since / 0.6)
            return (yaw: turn.yaw * ease, pitch: turn.pitch * ease)
        }
        #endif
        return Self.sway(since: swayStart, now: now)
    }

    /// How long after the card is let go the phone's turn is followed again — long enough for the
    /// spring to settle, so the two do not tug at the card together.
    private static var motionPause: TimeInterval { 1 }

    /// The card has just been put down: the sway starts again from nothing, and the phone's turn,
    /// once it is followed again, is measured from wherever the phone is by then.
    private func letGo() {
        swayStart = .now
        settledOnce = true
        #if os(iOS)
        motion.rest()
        #endif
    }

    /// A slow figure of eight, coming up over the first second and a half after a rest.
    private static func sway(since start: Date, now: Date) -> (yaw: Double, pitch: Double) {
        let t = max(0, now.timeIntervalSince(start))
        let ease = min(1, t / 1.5)
        return (yaw: sin(t * 0.8) * 12 * ease, pitch: sin(t * 0.55) * 5 * ease)
    }

    private var drag: some Gesture {
        DragGesture(minimumDistance: 4)
            .onChanged { value in
                if !isDragging {
                    // Whatever the sway or the phone had turned the card to becomes where the
                    // finger picks it up.
                    yaw += reduceMotion ? 0 : drift(at: .now).yaw
                    isDragging = true
                }
                dragYaw = value.translation.width * 0.5
                pitch = min(18, max(-18, -value.translation.height * 0.15))
            }
            .onEnded { value in
                let thrown = yaw + value.predictedEndTranslation.width * 0.5
                yaw += dragYaw
                dragYaw = 0
                isDragging = false
                letGo()
                withAnimation(settle) {
                    yaw = (thrown / 180).rounded() * 180
                    pitch = 0
                }
            }
    }
}

#if os(iOS)
/// The phone's turn since a moment of rest, as the card's answer to it: the other way, and no
/// further than `limit`. Read on every frame the card draws rather than pushed from a queue — the
/// card is drawn every frame anyway, and nothing has to cross from a sensor thread.
///
/// `deviceMotion` asks for no permission: it is the activity and pedometer APIs that do.
@MainActor
private final class CardMotion {
    private let manager = CMMotionManager()
    /// Where the phone was when the card was last at rest; the turn is measured from here.
    private var reference: CMAttitude?

    /// How far the card turns at most, in degrees, however far the phone does.
    private static let limit: Double = 20

    var isAvailable: Bool { manager.isDeviceMotionAvailable }

    func start() {
        guard isAvailable, !manager.isDeviceMotionActive else { return }
        manager.deviceMotionUpdateInterval = 1.0 / 60
        manager.startDeviceMotionUpdates()
    }

    func stop() {
        manager.stopDeviceMotionUpdates()
        reference = nil
    }

    /// Forget where the phone was: the next reading is the new rest.
    func rest() { reference = nil }

    /// In degrees: `yaw` about the card's vertical, from the phone turning left or right in the
    /// hand; `pitch` about its horizontal, from the phone tipping towards or away.
    func turn() -> (yaw: Double, pitch: Double) {
        guard let attitude = manager.deviceMotion?.attitude.copy() as? CMAttitude else { return (0, 0) }
        guard let reference else {
            reference = attitude
            return (0, 0)
        }
        attitude.multiply(byInverseOf: reference)
        func degrees(_ radians: Double) -> Double {
            min(Self.limit, max(-Self.limit, radians * 180 / .pi))
        }
        return (yaw: -degrees(attitude.roll), pitch: -degrees(attitude.pitch))
    }
}
#endif

/// The card at an angle. `Animatable`, so that which side is showing is decided from the angle as
/// it is in the middle of a turn, not from where the turn will end.
private struct TurnedCard<Front: View, Back: View>: View, Animatable {
    var yaw: Double
    var pitch: Double
    let swayYaw: Double
    let swayPitch: Double
    let front: (Holo) -> Front
    let back: (Holo) -> Back

    nonisolated var animatableData: AnimatablePair<Double, Double> {
        get { AnimatablePair(yaw, pitch) }
        set { (yaw, pitch) = (newValue.first, newValue.second) }
    }

    var body: some View {
        let turn = yaw + swayYaw
        let tilt = pitch + swayPitch
        let radians = turn * .pi / 180
        let showsFront = cos(radians) >= 0
        // Bright as it turns away from face on, and a little with the tilt.
        let holo = Holo(phase: (turn + tilt * 2) * .pi / 180,
                        strength: 0.3 + 0.6 * abs(sin(radians)) + 0.3 * abs(sin(tilt * .pi / 180)))

        ZStack {
            front(holo)
                .opacity(showsFront ? 1 : 0)
                .accessibilityHidden(!showsFront)
            back(holo)
                .rotation3DEffect(.degrees(180), axis: (x: 0, y: 1, z: 0))
                .opacity(showsFront ? 0 : 1)
                .accessibilityHidden(true)
        }
        .fixedSize()
        // The side turned away from the light, a shade darker — the one thing that makes a white
        // card read as turned and not as squeezed.
        .overlay {
            RoundedRectangle(cornerRadius: Theme.Radius.qrCard, style: .continuous)
                .fill(.black.opacity(0.12 * abs(sin(radians))))
                .allowsHitTesting(false)
        }
        .shadow(color: .black.opacity(0.2), radius: Theme.Spacing.generous, y: Theme.Spacing.normal)
        .rotation3DEffect(.degrees(tilt), axis: (x: 1, y: 0, z: 0), perspective: 0.6)
        .rotation3DEffect(.degrees(turn), axis: (x: 0, y: 1, z: 0), perspective: 0.6)
    }
}
