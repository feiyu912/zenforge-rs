import SwiftUI

/// Lightweight ambient backdrop behind the floating pill composer: a soft
/// top-edge breathing radial mist plus a subtle drifting starfield/dust layer.
/// Purely decorative and non-interactive (`.allowsHitTesting(false)`).
struct ComposerAmbientBackdrop: View {
    var isStreaming: Bool = false
    var particleCount: Int = 36

    /// Deterministic particle seeds so layout stays stable across redraws.
    private let particles: [Particle]

    init(isStreaming: Bool = false, particleCount: Int = 36) {
        self.isStreaming = isStreaming
        self.particleCount = particleCount
        self.particles = Particle.makeSet(count: particleCount)
    }

    var body: some View {
        ZStack {
            // Soft top-edge breathing radial mist, intensifying when streaming.
            TimelineView(.animation(minimumInterval: 1.0 / 30.0)) { timeline in
                let t = timeline.date.timeIntervalSinceReferenceDate
                let breath = 0.5 + 0.5 * sin(t * (isStreaming ? 1.7 : 1.1))
                RadialGradient(
                    colors: [
                        Color(hex: 0xBFD8FF).opacity(0.30),
                        Color(hex: 0x8FB6FF).opacity(0.13),
                        Color(hex: 0x4F8EF7).opacity(0.04),
                        .clear,
                    ],
                    center: .top,
                    startRadius: 0,
                    endRadius: 330
                )
                .scaleEffect(isStreaming ? 1.10 + 0.05 * breath : 0.98 + 0.03 * breath)
                .opacity(isStreaming ? 0.85 + 0.15 * breath : 0.50 + 0.14 * breath)
            }

            // Drifting starfield/dust particles.
            TimelineView(.animation(minimumInterval: 1.0 / 30.0)) { timeline in
                let t = timeline.date.timeIntervalSinceReferenceDate
                Canvas { context, size in
                    drawParticles(in: &context, size: size, time: t)
                }
            }
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    // MARK: - Particles

    private func drawParticles(in context: inout GraphicsContext, size: CGSize, time: TimeInterval) {
        guard size.width > 0, size.height > 0 else { return }
        let speed = isStreaming ? 1.6 : 1.0

        for particle in particles {
            let progress = (particle.y + time * particle.riseSpeed * speed).truncatingRemainder(dividingBy: 1)
            let normalizedY = progress < 0 ? progress + 1 : progress
            let y = normalizedY * (size.height + 24) - 12
            let sway = sin(time * particle.swaySpeed * speed + particle.phase) * particle.swayAmplitude
            let x = (particle.x * size.width) + sway

            let twinkle = 0.62 + 0.38 * sin(time * particle.twinkleSpeed + particle.phase * 1.7)
            let alpha = particle.opacity * twinkle
            let radius = particle.radius

            let rect = CGRect(x: x - radius, y: y - radius, width: radius * 2, height: radius * 2)
            context.fill(
                Path(ellipseIn: rect),
                with: .color(particle.color.opacity(alpha))
            )
        }
    }

    // MARK: - Particle model

    private struct Particle {
        let x: CGFloat
        let y: CGFloat
        let radius: CGFloat
        let opacity: Double
        let riseSpeed: Double
        let swaySpeed: Double
        let swayAmplitude: CGFloat
        let phase: Double
        let twinkleSpeed: Double
        let color: Color

        static func makeSet(count: Int) -> [Particle] {
            var rng = SplitMix64(seed: 0x5EED_123524)
            var result: [Particle] = []
            result.reserveCapacity(count)
            for _ in 0..<count {
                let x = CGFloat(rng.nextUnit())
                let y = CGFloat(rng.nextUnit())
                let radius = CGFloat(0.8 + rng.nextUnit() * 1.0)
                let opacity = 0.08 + rng.nextUnit() * 0.30
                let riseSpeed = 0.010 + rng.nextUnit() * 0.024
                let swaySpeed = 0.18 + rng.nextUnit() * 0.42
                let swayAmplitude = CGFloat(4 + rng.nextUnit() * 14)
                let phase = rng.nextUnit() * .pi * 2
                let twinkleSpeed = 0.35 + rng.nextUnit() * 0.9
                let isIcy = rng.nextUnit() < 0.55
                let color = isIcy ? Color(hex: 0xBFE0FF) : Color.white
                result.append(Particle(
                    x: x,
                    y: y,
                    radius: radius,
                    opacity: opacity,
                    riseSpeed: riseSpeed,
                    swaySpeed: swaySpeed,
                    swayAmplitude: swayAmplitude,
                    phase: phase,
                    twinkleSpeed: twinkleSpeed,
                    color: color
                ))
            }
            return result
        }
    }
}

/// Deterministic PRNG so ambient particles look identical on every render.
private struct SplitMix64 {
    private var state: UInt64

    init(seed: UInt64) {
        self.state = seed
    }

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 426)) ^ 0x1F2E_3D4C_5B6A_7988
        z = (z &* 0xBF58_476D_1CE4_E5B9)
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }

    mutating func nextUnit() -> Double {
        Double(next() >> 11) / Double(1 << 53)
    }
}

/// Subtle breathing concentric pulse ring for active streaming runs and the
/// live WebSocket status dot.
struct StreamingPulseDot: View {
    var color: Color = Color(hex: 0x34C759)
    var isActive: Bool = true

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 60.0)) { timeline in
            let t = timeline.date.timeIntervalSinceReferenceDate
            let phase = isActive ? (t.truncatingRemainder(dividingBy: 1.6)) / 1.6 : 0.0

            ZStack {
                if isActive {
                    ForEach(0..<2, id: \.self) { ring in
                        let p = (phase + Double(ring) * 0.5).truncatingRemainder(dividingBy: 1)
                        Circle()
                            .stroke(color.opacity(0.42 * (1 - p)), lineWidth: 1)
                            .scaleEffect(1 + p * 2.6)
                    }
                }
                Circle()
                    .fill(color)
                    .frame(width: 6, height: 6)
                    .scaleEffect(isActive ? 1 + 0.06 * sin(t * 3.2) : 1)
            }
            .frame(width: 16, height: 16)
            .allowsHitTesting(false)
        }
    }
}
