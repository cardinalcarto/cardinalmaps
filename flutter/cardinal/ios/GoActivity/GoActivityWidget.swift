// Go mode's Live Activity, drawn: the Lock Screen card (D5), the Dynamic Island's
// compact, minimal and expanded presentations (D4), and both lit up for the approach
// alert (D6). It lays out what the app sends (`GoActivityAttributes.ContentState`),
// which is worded in Dart; nothing here decides what the trip says.

import ActivityKit
import SwiftUI
import WidgetKit

@main
struct GoActivityBundle: WidgetBundle {
  var body: some Widget {
    GoActivityWidget()
  }
}

/// What a tap on the activity opens: go mode's screen (`goLink` in `lib/routes.dart`,
/// taken by `GoLinkObserver`). Each install has its own URL scheme.
let goLink = (Bundle.main.object(forInfoDictionaryKey: "CardinalURLScheme") as? String)
  .flatMap { URL(string: "\($0):///go") }

struct GoActivityWidget: Widget {
  var body: some WidgetConfiguration {
    ActivityConfiguration(for: GoActivityAttributes.self) { context in
      GoLockScreenView(appName: context.attributes.appName, state: context.state)
        .widgetURL(goLink)
    } dynamicIsland: { context in
      let state = context.state
      // The Dynamic Island is black in light and dark alike.
      let palette = GoPalette.dark
      return DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
          GoBadgeView(badge: state.badge, palette: palette)
            .padding(.leading, 4)
        }
        DynamicIslandExpandedRegion(.trailing) {
          GoHeaderTrailing(state: state, palette: palette)
            .padding(.trailing, 4)
        }
        DynamicIslandExpandedRegion(.bottom) {
          GoBody(state: state, palette: palette)
            .padding(.horizontal, 4)
        }
      } compactLeading: {
        GoBadgeView(badge: state.badge, palette: palette, size: 13)
      } compactTrailing: {
        GoSpansText(spans: [state.compact], palette: palette)
          .font(.system(size: 15, weight: .semibold))
          .lineLimit(1)
      } minimal: {
        GoMinimalView(state: state, palette: palette)
      }
      .keylineTint(state.badge.background(palette))
      .widgetURL(goLink)
    }
  }
}

// MARK: - Palette

/// The mocks' colors: the Lock Screen follows light and dark; the Dynamic Island is
/// always dark.
struct GoPalette {
  let primary: Color
  let secondary: Color
  let live: Color
  let late: Color
  let you: Color
  let accent: Color
  /// Text on [accent].
  let onAccent: Color
  let trackBackground: Color
  let fill: Color
  let background: Color

  static let dark = GoPalette(
    primary: .white,
    secondary: Color(hex: "B9BEC6")!,
    live: Color(hex: "7FD99A")!,
    late: Color(hex: "FF8A80")!,
    you: Color(hex: "6EA2FF")!,
    accent: Color(hex: "8BD0EF")!,
    onAccent: .black,
    trackBackground: Color(hex: "3A4146")!,
    fill: Color.white.opacity(0.16),
    background: Color(red: 28 / 255, green: 30 / 255, blue: 34 / 255).opacity(0.72))

  static let light = GoPalette(
    primary: Color(hex: "171C1F")!,
    secondary: Color(hex: "40484C")!,
    live: Color(hex: "1B7A3A")!,
    late: Color(hex: "BA1A1A")!,
    you: Color(hex: "2F6FED")!,
    accent: Color(hex: "116682")!,
    onAccent: .white,
    trackBackground: Color(hex: "C3CCD1")!,
    fill: Color.black.opacity(0.08),
    background: Color(hex: "F3F6F8")!.opacity(0.85))

  static func of(_ scheme: ColorScheme) -> GoPalette {
    scheme == .dark ? .dark : .light
  }

  /// The color of a span's tone; the text color for any tone not known.
  func color(_ tone: String) -> Color {
    switch tone {
    case "secondary": return secondary
    case "live": return live
    case "late": return late
    case "you": return you
    case "accent": return accent
    default: return primary
    }
  }
}

extension Color {
  /// `RRGGBB`, with or without a leading `#`; nil for anything else.
  init?(hex: String?) {
    guard var hex = hex?.trimmingCharacters(in: .whitespaces) else { return nil }
    if hex.hasPrefix("#") { hex.removeFirst() }
    guard hex.count == 6, let value = UInt32(hex, radix: 16) else { return nil }
    self.init(
      red: Double((value >> 16) & 0xFF) / 255,
      green: Double((value >> 8) & 0xFF) / 255,
      blue: Double(value & 0xFF) / 255)
  }
}

extension GoActivityAttributes.Badge {
  /// The SF Symbol for the glyph.
  var symbol: String {
    switch glyph {
    case "bus": return "bus.fill"
    case "tram", "subway": return "tram.fill"
    case "rail": return "train.side.front.car"
    case "ferry": return "ferry.fill"
    case "cableway": return "cablecar.fill"
    case "walk": return "figure.walk"
    case "bike": return "bicycle"
    case "destination": return "flag.fill"
    default: return "bus.fill"
    }
  }

  /// Whether it's a route's badge, rather than a glyph in the rider's color.
  var isRoute: Bool {
    name != nil && glyph != "walk" && glyph != "bike" && glyph != "destination"
  }

  /// The route's color, or the rider's for a glyph alone; a light neutral blue for a
  /// route with none of its own, to show on the black island. The keyline, the
  /// minimal ring, the track and the stop mark.
  func background(_ palette: GoPalette) -> Color {
    isRoute ? (Color(hex: color) ?? Color(hex: "4A9BE0")!) : palette.you
  }

  /// What's behind [foreground]: the route's color; where [background] is a blue that
  /// white doesn't read on, a darker one: the itinerary's for a route without a
  /// color, the light palette's rider color for a glyph alone.
  func fill(_ palette: GoPalette) -> Color {
    guard isRoute else { return GoPalette.light.you }
    return Color(hex: color) ?? Color(hex: "1F6FB5")!
  }

  /// The route's text color, which Dart has already made to read on its color
  /// (`readableTextColor`); white on the blues above.
  func foreground() -> Color {
    isRoute && Color(hex: color) != nil ? (Color(hex: textColor) ?? .white) : .white
  }
}

// MARK: - Pieces

/// Spans run together into one line of text, each in its tone.
struct GoSpansText: View {
  let spans: [GoActivityAttributes.Span]
  let palette: GoPalette

  var body: some View {
    spans.reduce(Text(verbatim: "")) { text, span in
      var piece = Text(verbatim: span.text).foregroundColor(palette.color(span.tone))
      if span.tone == "strong" { piece = piece.bold() }
      return text + piece
    }
  }
}

/// The route's badge, in its colors: the vehicle and the route's name. A glyph alone,
/// in the rider's color, for the destination.
struct GoBadgeView: View {
  let badge: GoActivityAttributes.Badge
  let palette: GoPalette
  var size: CGFloat = 15

  var body: some View {
    if badge.isRoute, let name = badge.name {
      HStack(spacing: 3) {
        Image(systemName: badge.symbol)
          .font(.system(size: size * 0.9, weight: .semibold))
        Text(verbatim: name)
          .font(.system(size: size, weight: .bold))
          .lineLimit(1)
      }
      .foregroundColor(badge.foreground())
      .padding(.horizontal, size * 0.4)
      .padding(.vertical, size * 0.13)
      .background(
        RoundedRectangle(cornerRadius: size * 0.4, style: .continuous)
          .fill(badge.fill(palette)))
    } else {
      Image(systemName: badge.symbol)
        .font(.system(size: size * 0.85, weight: .semibold))
        .foregroundColor(.white)
        .frame(width: size * 1.55, height: size * 1.55)
        .background(Circle().fill(badge.fill(palette)))
    }
  }
}

/// Where the vehicle is headed, and the bell while the activity calls for attention.
struct GoHeaderTrailing: View {
  let state: GoActivityAttributes.ContentState
  let palette: GoPalette

  var body: some View {
    HStack(spacing: 6) {
      if let headsign = state.headsign {
        Text(verbatim: headsign)
          .font(.system(size: 15, weight: .semibold))
          .foregroundColor(state.attention ? palette.secondary : palette.primary)
          .lineLimit(1)
      }
      if state.attention {
        Image(systemName: "bell.fill")
          .font(.system(size: 15, weight: .semibold))
          .foregroundColor(palette.accent)
      }
    }
  }
}

/// The verb and the count ("leaves in 9 min") with what follows it, or a sentence.
struct GoHeadlineView: View {
  let headline: GoActivityAttributes.Headline
  let palette: GoPalette

  var body: some View {
    if let sentence = headline.sentence {
      VStack(alignment: .leading, spacing: 2) {
        Text(verbatim: sentence)
          .font(.system(size: 24, weight: .bold))
          .foregroundColor(palette.primary)
          .lineLimit(2)
          .minimumScaleFactor(0.8)
        if !headline.detail.isEmpty {
          GoSpansText(spans: headline.detail, palette: palette)
            .font(.system(size: 15))
            .lineLimit(1)
        }
      }
    } else {
      HStack(alignment: .firstTextBaseline, spacing: 6) {
        if let verb = headline.verb {
          Text(verbatim: verb)
            .font(.system(size: 15))
            .foregroundColor(palette.secondary)
        }
        (Text(verbatim: headline.value ?? "")
          .font(.system(size: 32, weight: .bold))
          + Text(verbatim: headline.unit.map { " \($0)" } ?? "")
          .font(.system(size: 16, weight: .bold)))
          .foregroundColor(palette.color(headline.tone))
          .lineLimit(1)
          .layoutPriority(1)
        Spacer(minLength: 4)
        GoSpansText(spans: headline.detail, palette: palette)
          .font(.system(size: 15))
          .lineLimit(1)
      }
    }
  }
}

/// The bar: the walk and the time to spare, or the route's line with its stops.
struct GoTrackView: View {
  let track: GoActivityAttributes.Track
  let badge: GoActivityAttributes.Badge
  let palette: GoPalette

  private func at(_ x: Double) -> CGFloat { CGFloat(min(max(x, 0), 1)) }

  var body: some View {
    let route = badge.background(palette)
    GeometryReader { geometry in
      let width = geometry.size.width
      let y = geometry.size.height / 2
      ZStack(alignment: .topLeading) {
        if track.kind == "walk" {
          let you = at(track.you ?? 0)
          let stop = at(track.stop)
          // The time to spare, from the stop to the vehicle leaving. The walk to the
          // destination has no vehicle: its end is the destination.
          if let vehicle = track.vehicle, at(vehicle) > stop {
            Capsule()
              .fill(palette.live.opacity(0.38))
              .frame(width: (at(vehicle) - stop) * width, height: 6)
              .position(x: (stop + at(vehicle)) / 2 * width, y: y)
          }
          // The rider's walk, as dots, from where they are to the stop.
          Path { path in
            path.move(to: CGPoint(x: you * width, y: y))
            path.addLine(to: CGPoint(x: stop * width, y: y))
          }
          .stroke(palette.you, style: StrokeStyle(lineWidth: 4, lineCap: .round, dash: [0, 9]))
          if let vehicle = track.vehicle {
            GoVehicleMark(badge: badge, palette: palette)
              .position(x: at(vehicle) * width, y: y)
          }
          GoStopMark(color: route)
            .position(x: stop * width, y: y)
          GoYouMark(palette: palette)
            .position(x: you * width, y: y)
        } else {
          let passed = at(track.passed)
          Capsule()
            .fill(route)
            .frame(width: width, height: 6)
            .position(x: width / 2, y: y)
          if passed > 0 {
            Capsule()
              .fill(palette.trackBackground)
              .overlay(Capsule().fill(route.opacity(0.38)))
              .frame(width: passed * width, height: 6)
              .position(x: passed / 2 * width, y: y)
          }
          ForEach(Array(track.ticks.enumerated()), id: \.offset) { _, tick in
            Circle()
              .fill(Color.white)
              .opacity(at(tick) < passed ? 0.75 : 1)
              .frame(width: 4, height: 4)
              .position(x: at(tick) * width, y: y)
          }
          GoStopMark(color: route)
            .position(x: at(track.stop) * width, y: y)
          if let vehicle = track.vehicle {
            GoVehicleMark(badge: badge, palette: palette)
              .position(x: at(vehicle) * width, y: y)
          }
          if let you = track.you {
            GoYouMark(palette: palette)
              .position(x: at(you) * width, y: y)
          }
        }
      }
    }
    .frame(height: 26)
    .padding(.horizontal, 9)
  }
}

struct GoStopMark: View {
  let color: Color

  var body: some View {
    Circle()
      .fill(Color.white)
      .overlay(Circle().stroke(color, lineWidth: 3))
      .frame(width: 14, height: 14)
  }
}

struct GoYouMark: View {
  let palette: GoPalette

  var body: some View {
    Circle()
      .fill(palette.you)
      .overlay(Circle().stroke(Color.white, lineWidth: 3))
      .frame(width: 18, height: 18)
      .shadow(color: .black.opacity(0.4), radius: 1.5, y: 1)
  }
}

struct GoVehicleMark: View {
  let badge: GoActivityAttributes.Badge
  let palette: GoPalette

  var body: some View {
    Image(systemName: badge.isRoute ? badge.symbol : "bus.fill")
      .font(.system(size: 10, weight: .bold))
      .foregroundColor(badge.foreground())
      .frame(width: 20, height: 20)
      .background(Circle().fill(badge.fill(palette)))
      .overlay(Circle().stroke(Color.white, lineWidth: 1.5))
  }
}

/// The question's answers, as buttons that answer from the activity (iOS 17 and later).
@available(iOS 17.0, *)
struct GoAnswerButtons: View {
  let question: GoActivityAttributes.Question
  let palette: GoPalette

  var body: some View {
    HStack(spacing: 8) {
      ForEach(Array(question.choices.enumerated()), id: \.offset) { index, choice in
        Button(intent: GoAnswerIntent(question: question.id, answer: choice.answer)) {
          Text(verbatim: choice.label)
            .font(.system(size: 15, weight: .semibold))
            .lineLimit(1)
            .minimumScaleFactor(0.8)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 9)
            .foregroundColor(index == 0 ? palette.onAccent : palette.primary)
            .background(Capsule().fill(index == 0 ? palette.accent : palette.fill))
        }
        .buttonStyle(.plain)
      }
    }
    .padding(.top, 6)
  }
}

/// Under the header: the headline, then the answers while a question waits on them, or
/// else the bar and what's written under it.
struct GoBody: View {
  let state: GoActivityAttributes.ContentState
  let palette: GoPalette

  var body: some View {
    VStack(alignment: .leading, spacing: 2) {
      GoHeadlineView(headline: state.headline, palette: palette)
      if #available(iOS 17.0, *) {
        GoTrackOrAnswers(state: state, palette: palette)
      } else {
        // Below iOS 17 the activity can't take answers: the question is asked in a
        // notification as well (`GoLiveActivity.swift`).
        GoTrackAndLabels(state: state, palette: palette)
      }
    }
  }
}

/// The answers while a question waits on them, else the bar.
@available(iOS 17.0, *)
struct GoTrackOrAnswers: View {
  let state: GoActivityAttributes.ContentState
  let palette: GoPalette

  var body: some View {
    if let question = state.question {
      GoAnswerButtons(question: question, palette: palette)
    } else {
      GoTrackAndLabels(state: state, palette: palette)
    }
  }
}

/// The bar, and what's written under it at either end.
struct GoTrackAndLabels: View {
  let state: GoActivityAttributes.ContentState
  let palette: GoPalette

  var body: some View {
    VStack(alignment: .leading, spacing: 1) {
      if let track = state.track {
        GoTrackView(track: track, badge: state.badge, palette: palette)
      }
      if !state.trackStart.isEmpty || !state.trackEnd.isEmpty {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
          GoSpansText(spans: state.trackStart, palette: palette)
            .lineLimit(1)
          Spacer(minLength: 0)
          GoSpansText(spans: state.trackEnd, palette: palette)
            .lineLimit(1)
        }
        .font(.system(size: 13, weight: .medium))
      }
    }
  }
}

// MARK: - Presentations

/// The Lock Screen card, and the banner on iPhones without a Dynamic Island.
struct GoLockScreenView: View {
  let appName: String
  let state: GoActivityAttributes.ContentState
  @Environment(\.colorScheme) private var scheme

  var body: some View {
    let palette = GoPalette.of(scheme)
    VStack(alignment: .leading, spacing: 4) {
      HStack(spacing: 8) {
        GoBadgeView(badge: state.badge, palette: palette)
        if let headsign = state.headsign {
          Text(verbatim: headsign)
            .font(.system(size: state.attention ? 13 : 16, weight: .semibold))
            .foregroundColor(state.attention ? palette.secondary : palette.primary)
            .lineLimit(1)
        }
        Spacer(minLength: 4)
        if state.attention {
          Image(systemName: "bell.fill")
            .font(.system(size: 13, weight: .semibold))
            .foregroundColor(palette.accent)
        }
        Text(verbatim: appName)
          .font(.system(size: 13))
          .foregroundColor(palette.secondary)
      }
      GoBody(state: state, palette: palette)
    }
    .padding(.top, 14)
    .padding(.horizontal, 16)
    .padding(.bottom, 12)
    .activityBackgroundTint(palette.background)
    .activitySystemActionForegroundColor(palette.primary)
  }
}

/// The minimal Dynamic Island: the few characters in a ring of the route's color.
struct GoMinimalView: View {
  let state: GoActivityAttributes.ContentState
  let palette: GoPalette

  var body: some View {
    Text(verbatim: state.minimal)
      .font(.system(size: 13, weight: .bold))
      .foregroundColor(.white)
      .minimumScaleFactor(0.6)
      .lineLimit(1)
      .frame(width: 20, height: 20)
      .overlay(Circle().stroke(state.badge.background(palette), lineWidth: 2.5).frame(width: 25, height: 25))
  }
}
