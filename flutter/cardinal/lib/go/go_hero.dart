/// The top of go mode's screen: the bubble's number, large, with what it counts down
/// to, the bar under it, and the line under the bar, where go mode speaks.
library;

import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart' show CupertinoButton;
import 'package:material_ui/material_ui.dart';

import '../directions/connections.dart';
import '../directions/format.dart';
import '../directions/journey_list.dart' show streetTime;
import '../directions/option_row.dart' show isRoomyText, textLinesHeight;
import '../directions/transit_details.dart' show RouteBadge, riderColor;
import '../directions/transit_plan.dart';
import '../directions/transit_sheet.dart';
import '../directions/transit_timeline.dart';
import '../transit/countdown.dart';
import '../ui/adaptive.dart';
import '../units.dart';
import 'go_controller.dart';
import 'go_signals.dart';
import 'go_track.dart';

/// How go mode's top is laid out at a text scale: one height for every state but
/// waiting, which has no labels under its bar, and the prompts that take it over fit
/// in it, so nothing under it moves but as the state changes ([heightFor]).
/// Each line keeps the room its text takes at the scale; at the roomier text sizes
/// ([isRoomyText]) the number and its facts stack, and so do the bar's two labels.
@immutable
class GoHeroMetrics {
  const GoHeroMetrics._({
    required this.roomy,
    required this.top,
    required this.sub,
    required this.value,
    required this.labels,
    required this.line,
    required this.button,
    required this.promptHeader,
    required this.promptTitle,
    required this.promptMessage,
    required this.bigScaler,
  });

  factory GoHeroMetrics.of(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scaler = MediaQuery.textScalerOf(context);
    final roomy = isRoomyText(scaler);
    final big = scaler.clamp(maxScaleFactor: bigScaleLimit);
    double lines(TextStyle? style, [int n = 1, TextScaler? scaler]) =>
        textLinesHeight(
          context,
          style ?? const TextStyle(),
          lines: n,
          textScaler: scaler,
        );
    final badge = math.max(22.0, scaler.scale(text.labelLarge!.fontSize!) + 8);
    final button = math.max(36.0, lines(text.labelLarge) + 12);
    final bigLine = lines(bigStyle, 1, big);
    final facts = lines(text.bodyMedium);
    final label = lines(text.labelMedium);
    return GoHeroMetrics._(
      roomy: roomy,
      top: math.max(button, lines(titleStyle(context))),
      sub: math.max(badge, lines(text.bodyMedium, roomy ? 2 : 1)),
      value: roomy ? bigLine + facts : math.max(bigLine, facts),
      labels: roomy ? label * 2 : label,
      line: math.max(
        button,
        // A badge in a line of text is scaled with it, from its unscaled height.
        _badgeLine(context, text.bodyMedium, scaler.scale(22)),
      ),
      button: button,
      promptHeader: math.max(badge, lines(text.labelMedium)),
      promptTitle: lines(promptTitleStyle(context), 2),
      promptMessage: lines(text.bodyMedium, 2),
      bigScaler: big,
    );
  }

  /// The most the number is scaled with the text: it's large already.
  static const bigScaleLimit = 2.0;

  /// The space between lines, and around the whole.
  static const gap = 4.0;
  static const padding = EdgeInsets.fromLTRB(16, 4, 16, 12);

  static const bigStyle = TextStyle(
    fontSize: 40,
    fontWeight: FontWeight.w700,
    height: 1.1,
    fontFeatures: [FontFeature.tabularFigures()],
  );

  static TextStyle? titleStyle(BuildContext context) =>
      Theme.of(context).textTheme.titleMedium
          ?.copyWith(fontWeight: FontWeight.w600);

  static TextStyle? promptTitleStyle(BuildContext context) =>
      Theme.of(context).textTheme.titleLarge
          ?.copyWith(fontWeight: FontWeight.w700);

  final bool roomy;
  final double top;
  final double sub;
  final double value;
  final double labels;
  final double line;
  final double button;
  final double promptHeader;
  final double promptTitle;
  final double promptMessage;
  final TextScaler bigScaler;

  /// How tall a state's lines are, with the gaps between them: with the bar's
  /// labels, or without them and their gap.
  double _state({bool labelled = true}) =>
      top +
      sub +
      value +
      GoTrackBar.barHeight +
      line +
      gap * 4 +
      (labelled ? labels + gap : 0);

  /// How tall a prompt's are.
  double get _prompt =>
      promptHeader + promptTitle + promptMessage + button + gap * 4;

  /// How tall the top is, its padding included, whatever state it shows.
  double get height => math.max(_state(), _prompt) + padding.vertical;

  /// How tall the top is in [state], its padding included: as tall as [height] but
  /// while waiting, which leaves the bar's labels out ([GoView.labels]). A prompt
  /// that takes it over fits either way.
  double heightFor(GoState state) =>
      math.max(_state(labelled: state != GoState.waiting), _prompt) +
      padding.vertical;
}

/// Go mode's top, as its controller has the trip at [now]: see the library's
/// description. The question go mode waits on the rider for ([RodePastPrompt]) takes
/// it over, in the same room.
///
/// End ends go mode with no question, as Done does once arrived. [onChangeLine] opens
/// the list of lines that left the stop, from "On the 44? Change".
class GoHero extends StatelessWidget {
  const GoHero({
    super.key,
    required this.controller,
    required this.now,
    required this.units,
    required this.onEnd,
    required this.onChangeLine,
  });

  final GoController controller;
  final DateTime now;
  final UnitSystem units;
  final VoidCallback onEnd;
  final ValueChanged<LineCorrection> onChangeLine;

  @override
  Widget build(BuildContext context) {
    final metrics = GoHeroMetrics.of(context);
    final chain = controller.chain;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final cupertino = isCupertinoOf(context);
    final prompt = controller.notices.whereType<RodePastPrompt>().firstOrNull;
    final approaching =
        controller.state == GoState.riding &&
        controller.notices.any((n) => n is ApproachAlert);
    final Widget content;
    if (chain == null) {
      content = const SizedBox.shrink();
    } else if (prompt != null) {
      content = _Prompt(
        controller: controller,
        notice: prompt,
        chain: chain,
        metrics: metrics,
      );
    } else {
      content = _StateLines(
        controller: controller,
        chain: chain,
        now: now,
        units: units,
        metrics: metrics,
        onEnd: onEnd,
        onChangeLine: onChangeLine,
      );
    }
    // A prompt, and the ride from its approach alert on, take the container's tone.
    final tone = prompt != null || approaching;
    final fill = tone
        ? scheme.primaryContainer
        : cupertino
        ? groupedRowColor(context)
        : null;
    final rounded = prompt != null || cupertino;
    // Only waiting is shorter, its bar unlabelled: the top eases to it and back,
    // its lines held at the top and clipped while it grows.
    final height = metrics.heightFor(controller.state);
    return AnimatedContainer(
      duration: const Duration(milliseconds: 250),
      curve: Curves.easeOut,
      height: height,
      clipBehavior: Clip.hardEdge,
      decoration: const BoxDecoration(),
      child: OverflowBox(
        alignment: Alignment.topCenter,
        minHeight: height,
        maxHeight: height,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 250),
          curve: Curves.easeOut,
          margin: rounded
              ? const EdgeInsets.symmetric(horizontal: 8)
              : EdgeInsets.zero,
          padding: rounded
              ? GoHeroMetrics.padding.copyWith(left: 8, right: 8)
              : GoHeroMetrics.padding,
          decoration: BoxDecoration(
            color: fill,
            borderRadius: BorderRadius.circular(rounded ? 20 : 0),
          ),
          child: DefaultTextStyle.merge(
            style: TextStyle(color: tone ? scheme.onPrimaryContainer : null),
            child: IconTheme.merge(
              data: IconThemeData(
                color: tone ? scheme.onPrimaryContainer : null,
              ),
              child: content,
            ),
          ),
        ),
      ),
    );
  }
}

/// A button of go mode's top, [height] tall whatever its label says: filled, tonal or
/// outlined, Material's or, on iOS, a capsule.
class GoButton extends StatelessWidget {
  const GoButton({
    super.key,
    required this.label,
    required this.onPressed,
    required this.height,
    this.kind = GoButtonKind.filled,
    this.icon,
    this.color,
  });

  final String label;
  final VoidCallback? onPressed;
  final double height;
  final GoButtonKind kind;
  final IconData? icon;

  /// The label's color, as End's error red; null for the kind's own.
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final style = Theme.of(context).textTheme.labelLarge;
    final text = Text(
      label,
      maxLines: 1,
      softWrap: false,
      style: color == null ? null : TextStyle(color: color),
    );
    // One line, shrunk to fit rather than cut off.
    final child = FittedBox(
      fit: BoxFit.scaleDown,
      child: icon == null
          ? text
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(icon, size: 18, color: color),
                const SizedBox(width: 6),
                text,
              ],
            ),
    );
    final line = textLinesHeight(context, style ?? const TextStyle());
    final size = Size(0, height);
    if (isCupertinoOf(context)) {
      final radius = BorderRadius.circular(100);
      const padding = EdgeInsets.symmetric(horizontal: 14);
      return switch (kind) {
        GoButtonKind.filled => CupertinoButton.filled(
          minimumSize: size,
          padding: padding,
          borderRadius: radius,
          onPressed: onPressed,
          child: SizedBox(height: line, child: child),
        ),
        _ => CupertinoButton.tinted(
          minimumSize: size,
          padding: padding,
          borderRadius: radius,
          onPressed: onPressed,
          child: SizedBox(height: line, child: child),
        ),
      };
    }
    final buttonStyle = ButtonStyle(
      minimumSize: WidgetStatePropertyAll(size),
      maximumSize: WidgetStatePropertyAll(Size(double.infinity, height)),
      padding: const WidgetStatePropertyAll(
        EdgeInsets.symmetric(horizontal: 14),
      ),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      visualDensity: VisualDensity.standard,
    );
    final body = SizedBox(height: line, child: child);
    return switch (kind) {
      GoButtonKind.filled => FilledButton(
        style: buttonStyle,
        onPressed: onPressed,
        child: body,
      ),
      GoButtonKind.tonal => FilledButton.tonal(
        style: buttonStyle,
        onPressed: onPressed,
        child: body,
      ),
      GoButtonKind.outlined => OutlinedButton(
        style: buttonStyle,
        onPressed: onPressed,
        child: body,
      ),
    };
  }
}

enum GoButtonKind { filled, tonal, outlined }

/// A state's lines: what the rider is doing, and its End; what the number counts down
/// to; the number and its facts; the bar and its labels; and the line under the bar.
class _StateLines extends StatelessWidget {
  const _StateLines({
    required this.controller,
    required this.chain,
    required this.now,
    required this.units,
    required this.metrics,
    required this.onEnd,
    required this.onChangeLine,
  });

  final GoController controller;
  final ConnectionChain chain;
  final DateTime now;
  final UnitSystem units;
  final GoHeroMetrics metrics;
  final VoidCallback onEnd;
  final ValueChanged<LineCorrection> onChangeLine;

  @override
  Widget build(BuildContext context) {
    final view = GoView.of(context, controller, now: now, units: units);
    final theme = Theme.of(context);
    final text = theme.textTheme;
    final scheme = theme.colorScheme;
    final arrived = controller.state == GoState.arrived;
    final end = arrived
        ? GoButton(label: 'Done', onPressed: onEnd, height: metrics.button)
        : GoButton(
            label: 'End',
            onPressed: onEnd,
            height: metrics.button,
            kind: GoButtonKind.outlined,
            color: scheme.error,
          );
    final muted = text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant);
    final big = MediaQuery(
      data: MediaQuery.of(context).copyWith(textScaler: metrics.bigScaler),
      child: Text.rich(
        view.number,
        style: GoHeroMetrics.bigStyle.copyWith(color: view.numberColor),
        maxLines: 1,
        softWrap: false,
      ),
    );
    final facts = Text.rich(
      view.facts,
      style: muted,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
    );
    final labelStyle = text.labelMedium?.copyWith(
      color: scheme.onSurfaceVariant,
    );
    final labels = view.labels;
    final left = labels == null
        ? null
        : Text.rich(
            labels.left,
            style: labelStyle,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          );
    final right = labels == null
        ? null
        : Text.rich(
            labels.right,
            style: labelStyle,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            textAlign: metrics.roomy ? TextAlign.start : TextAlign.end,
          );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      spacing: GoHeroMetrics.gap,
      children: [
        SizedBox(
          height: metrics.top,
          child: Row(
            spacing: 8,
            children: [
              view.lead,
              Expanded(
                child: Text(
                  view.title,
                  style: GoHeroMetrics.titleStyle(context),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              end,
            ],
          ),
        ),
        SizedBox(
          height: metrics.sub,
          child: Row(
            spacing: 6,
            crossAxisAlignment: metrics.roomy
                ? CrossAxisAlignment.start
                : CrossAxisAlignment.center,
            children: [
              if (view.subLead case final lead?)
                Text(
                  lead,
                  style: muted?.copyWith(fontWeight: FontWeight.w600),
                  maxLines: 1,
                ),
              ?view.subBadge,
              Expanded(
                child: Text(
                  view.sub,
                  style: muted,
                  maxLines: metrics.roomy ? 2 : 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
        ),
        SizedBox(
          height: metrics.value,
          child: metrics.roomy
              ? Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Expanded(
                      child: FittedBox(
                        fit: BoxFit.scaleDown,
                        alignment: AlignmentDirectional.centerStart,
                        child: big,
                      ),
                    ),
                    facts,
                  ],
                )
              : LayoutBuilder(
                  builder: (context, constraints) => Row(
                    crossAxisAlignment: CrossAxisAlignment.baseline,
                    textBaseline: TextBaseline.alphabetic,
                    children: [
                      // The number gives way last: it shrinks only if the line
                      // can't hold it alone.
                      ConstrainedBox(
                        constraints: BoxConstraints(
                          maxWidth: constraints.maxWidth - 10,
                        ),
                        child: FittedBox(fit: BoxFit.scaleDown, child: big),
                      ),
                      const SizedBox(width: 10),
                      Expanded(child: facts),
                    ],
                  ),
                ),
        ),
        view.bar,
        if (left != null && right != null)
          SizedBox(
            height: metrics.labels,
            child: metrics.roomy
                ? Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [left, right],
                  )
                : Row(
                    spacing: 8,
                    children: [
                      Expanded(child: left),
                      Flexible(child: right),
                    ],
                  ),
          ),
        SizedBox(
          height: metrics.line,
          child: GoLine(
            controller: controller,
            view: view,
            metrics: metrics,
            onChangeLine: onChangeLine,
          ),
        ),
      ],
    );
  }
}

/// The line under the bar: what the rider does next, or what go mode tells them,
/// which takes its place.
///
/// | Showing | Says | Does |
/// |---|---|---|
/// | a [LineCorrection] | "On the 44?" | Change: the lines that left the stop |
/// | a [TightConnection] | "Tight connection: the 40 may leave before you get there" | Switch: its next option, if it has one |
/// | planning again | "Planning from here", or "No 40 connects · planning from here" | |
/// | planning again failed ([GoController.replanError]) | "Couldn't plan from here" | Re-plan |
/// | a ride with no connection | "No 40 connects" | Re-plan |
/// | a [TripRetimed] | "Trip re-timed · arrive 9:35 AM" | Undo; and dismiss |
/// | the ride's departure [GoController.left], none of its line after it that day ([DepartureLeft.noMoreToday]) | "No more departures today" | Re-plan |
/// | otherwise | what's next ([GoView.then]) | |
class GoLine extends StatelessWidget {
  const GoLine({
    super.key,
    required this.controller,
    required this.view,
    required this.metrics,
    required this.onChangeLine,
  });

  final GoController controller;
  final GoView view;
  final GoHeroMetrics metrics;
  final ValueChanged<LineCorrection> onChangeLine;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final chain = controller.chain!;
    final notices = controller.notices;
    final at = view.clockOf(context);
    String route(TransitRoute? r) => r?.name ?? 'vehicle';
    final broken = chain.brokenAt;
    final brokenRoute = broken == null ? null : chain.rides[broken].route;

    ({
      IconData? icon,
      InlineSpan text,
      String? action,
      VoidCallback? onAction,
      GoNotice? dismiss,
      bool tinted,
    })
    line;
    if (notices.whereType<LineCorrection>().firstOrNull case final card?) {
      line = (
        icon: Icons.help_outline,
        text: TextSpan(text: 'On the ${route(card.assumed.route)}?'),
        action: 'Change',
        onAction: () => onChangeLine(card),
        dismiss: null,
        tinted: true,
      );
    } else if (notices.whereType<TightConnection>().firstOrNull
        case final tight?) {
      final next = tight.nextOption;
      line = (
        icon: Icons.warning_amber_rounded,
        text: TextSpan(
          text:
              'Tight connection: the ${route(tight.route)} may leave before '
              'you get there',
        ),
        action: next == null ? null : 'Switch',
        onAction: next == null
            ? null
            : () => controller.select(tight.ride, next),
        dismiss: null,
        tinted: true,
      );
    } else if (controller.replanning) {
      line = (
        icon: Icons.alt_route,
        text: TextSpan(
          text: brokenRoute != null
              ? 'No ${route(brokenRoute)} connects · planning from here'
              : 'Planning from here',
        ),
        action: null,
        onAction: null,
        dismiss: null,
        tinted: true,
      );
    } else if (controller.replanError != null) {
      line = (
        icon: Icons.alt_route,
        text: const TextSpan(text: "Couldn't plan from here"),
        action: 'Re-plan',
        onAction: controller.replan,
        dismiss: null,
        tinted: true,
      );
    } else if (controller.left case DepartureLeft(noMoreToday: true)) {
      line = (
        icon: Icons.bedtime_outlined,
        text: const TextSpan(text: 'No more departures today'),
        action: 'Re-plan',
        onAction: controller.replan,
        dismiss: null,
        tinted: true,
      );
    } else if (broken != null) {
      line = (
        icon: Icons.alt_route,
        text: TextSpan(text: 'No ${route(brokenRoute)} connects'),
        action: 'Re-plan',
        onAction: controller.replan,
        dismiss: null,
        tinted: true,
      );
    } else if (notices.whereType<TripRetimed>().lastOrNull case final told?) {
      // When the trip arrives as go mode estimates it now, not as it did then.
      final arrival = controller.chain?.arrival;
      line = (
        icon: Icons.history,
        text: TextSpan(
          text: arrival == null
              ? 'Trip re-timed'
              : 'Trip re-timed · arrive ${at(arrival)}',
        ),
        action: told.previous == null ? null : 'Undo',
        onAction: () => controller.undo(told),
        dismiss: told,
        tinted: true,
      );
    } else {
      line = (
        icon: view.thenIcon,
        text: view.then,
        action: null,
        onAction: null,
        dismiss: null,
        tinted: false,
      );
    }
    final style = theme.textTheme.bodyMedium?.copyWith(
      color: line.tinted ? null : scheme.onSurfaceVariant,
    );
    final dismiss = line.dismiss;
    final row = Row(
      spacing: 6,
      children: [
        if (line.icon case final icon?)
          Icon(icon, size: 18, color: style?.color),
        Expanded(
          child: Text.rich(
            line.text,
            style: style,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
        ),
        if (line.action case final action?)
          GoButton(
            label: action,
            onPressed: line.onAction,
            height: metrics.button,
            kind: GoButtonKind.tonal,
          ),
        if (dismiss != null)
          SizedBox.square(
            dimension: metrics.button,
            child: IconButton(
              tooltip: 'Dismiss',
              padding: EdgeInsets.zero,
              iconSize: 18,
              icon: const Icon(Icons.close),
              onPressed: () => controller.dismiss(dismiss),
            ),
          ),
      ],
    );
    return AnimatedSwitcher(
      duration: const Duration(milliseconds: 200),
      child: DecoratedBox(
        key: ValueKey((line.text.toPlainText(), line.action)),
        decoration: BoxDecoration(
          color: line.tinted
              ? scheme.secondaryContainer.withValues(alpha: 0.7)
              : null,
          borderRadius: BorderRadius.circular(10),
        ),
        child: Padding(
          padding: EdgeInsets.symmetric(horizontal: line.tinted ? 8 : 0),
          child: row,
        ),
      ),
    );
  }
}

/// The question go mode waits on the rider for, in the top's room: "Still on the 44?"
/// with I got off and I'm on it.
class _Prompt extends StatelessWidget {
  const _Prompt({
    required this.controller,
    required this.notice,
    required this.chain,
    required this.metrics,
  });

  final GoController controller;
  final GoNotice notice;
  final ConnectionChain chain;
  final GoHeroMetrics metrics;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final text = theme.textTheme;
    final choice = notice.ride < chain.rides.length
        ? chain.rides[notice.ride]
        : null;
    final name = choice?.route?.name ?? 'vehicle';
    final String title, message, no;
    final VoidCallback onNo, onYes;
    switch (notice) {
      case RodePastPrompt(:final stop):
        title = 'Still on the $name?';
        message = 'You passed ${stop.name}, where this trip gets off.';
        no = 'I got off';
        onNo = () => controller.dismiss(notice);
        onYes = () => controller.stillOn(notice as RodePastPrompt);
      default:
        return const SizedBox.shrink();
    }
    return Semantics(
      liveRegion: true,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        spacing: GoHeroMetrics.gap,
        children: [
          SizedBox(
            height: metrics.promptHeader,
            child: Row(
              spacing: 6,
              children: [
                if (choice != null) RouteBadge(route: choice.route),
                Expanded(
                  child: Text(
                    'Go mode is waiting for your answer',
                    style: text.labelMedium,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ],
            ),
          ),
          SizedBox(
            height: metrics.promptTitle,
            child: Text(
              title,
              style: GoHeroMetrics.promptTitleStyle(context),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          SizedBox(
            height: metrics.promptMessage,
            child: Text(
              message,
              style: text.bodyMedium,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          const Spacer(),
          Row(
            spacing: 8,
            children: [
              Expanded(
                child: GoButton(
                  label: no,
                  onPressed: onNo,
                  height: metrics.button,
                  kind: GoButtonKind.tonal,
                ),
              ),
              Expanded(
                child: GoButton(
                  label: "I'm on it",
                  onPressed: onYes,
                  height: metrics.button,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

/// What go mode's top says of the trip at a moment, worked out from its controller:
/// see [GoHero] for where each part shows.
@immutable
class GoView {
  const GoView._({
    required this.lead,
    required this.title,
    required this.sub,
    this.subLead,
    required this.subBadge,
    required this.number,
    required this.numberColor,
    required this.facts,
    required this.bar,
    this.track,
    this.street,
    required this.labels,
    required this.then,
    required this.thenIcon,
    required this.offset,
  });

  factory GoView.of(
    BuildContext context,
    GoController controller, {
    required DateTime now,
    required UnitSystem units,
  }) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final chain = controller.chain!;
    final journey = chain.journey;
    final offset = journeyUtcOffset(journey);
    String at(DateTime t) => clock(context, t, utcOffset: offset);
    final live = liveColor(theme);
    final rider = riderColor(theme.brightness);
    final ride = controller.ride;
    final choice = ride == null ? null : chain.rides[ride];
    final rideColor = choice == null
        ? scheme.primary
        : parseRouteColor(choice.route?.color) ?? scheme.primary;
    final badge = choice == null ? null : RouteBadge(route: choice.route);
    final bubble = controller.bubble;

    InlineSpan minutes(int? m, {Color? color}) => TextSpan(
      children: [
        TextSpan(text: m == null ? '–' : (m <= 0 ? 'Now' : '$m')),
        if (m != null && m > 0)
          TextSpan(
            text: ' min',
            style: theme.textTheme.titleLarge?.copyWith(
              color: color,
              fontWeight: FontWeight.w600,
            ),
          ),
      ],
    );

    /// A departure's time as it runs: the scheduled one struck before a live one
    /// that differs, then how late or early, or that it's scheduled.
    InlineSpan timed({
      required DateTime leaves,
      required DateTime? scheduled,
      required bool realtime,
      required int delay,
    }) {
      final off = (delay.abs() / 60).round();
      return TextSpan(
        children: [
          if (realtime && scheduled != null && at(scheduled) != at(leaves)) ...[
            TextSpan(
              text: at(scheduled),
              style: const TextStyle(decoration: TextDecoration.lineThrough),
            ),
            const TextSpan(text: ' '),
          ],
          TextSpan(
            text: at(leaves),
            style: TextStyle(
              fontWeight: FontWeight.w600,
              color: realtime ? live : scheme.onSurface,
            ),
          ),
          if (!realtime)
            const TextSpan(text: ' · Scheduled')
          else if (off > 0)
            TextSpan(
              text: delay > 0 ? ' · $off min late' : ' · $off min early',
              style: TextStyle(color: delay > 0 ? scheme.error : live),
            ),
        ],
      );
    }

    /// The departure [choice] takes, as [timed] writes it.
    InlineSpan departs(RideChoice choice) {
      final d = choice.departure;
      final leaves = choice.departureTime;
      if (leaves == null) return const TextSpan(text: 'No departure left');
      return timed(
        leaves: leaves,
        scheduled:
            d?.scheduledDeparture ?? choice.ride.boarding.scheduledDeparture,
        realtime: choice.realtime,
        delay: d?.delaySeconds ?? choice.ride.delaySeconds ?? 0,
      );
    }

    // Once the departure of the ride ahead has left, the next of its line counts in
    // its place ("Next 44"); with none that day, the line says so; when that isn't
    // known, only that it left is said ("44 left", "Left 8:44").
    final departed = controller.left;
    final next = choice == null ? null : departed?.nextDeparture;
    final leavesAt = departed == null ? choice?.departureTime : next?.departure;
    final nextRealtime = departed == null
        ? choice?.realtime ?? false
        : next?.realtime ?? false;

    /// Beside the number: when the departure counted to leaves, or once it has left
    /// with none after it known, when it left.
    InlineSpan leaving(RideChoice choice) => switch ((departed, next)) {
      (null, _) => departs(choice),
      (final gone?, null) => TextSpan(text: 'Left ${at(gone.at)}'),
      (_, final next?) => timed(
        leaves: next.departure,
        scheduled: next.scheduledDeparture,
        realtime: next.realtime,
        delay: next.delaySeconds ?? 0,
      ),
    };

    /// What follows [ride]: the walk to the next ride and when it leaves, or the way
    /// to the destination.
    (IconData?, InlineSpan) after(int ride) {
      final legs = journey.legs;
      final rideLeg = legs.indexOf(chain.rides[ride].ride);
      final next = ride + 1 < chain.rides.length ? chain.rides[ride + 1] : null;
      final to = next == null ? legs.length : legs.indexOf(next.ride);
      final street = legs
          .sublist(rideLeg + 1, to)
          .whereType<StreetLeg>()
          .where((l) => l.duration >= 30)
          .firstOrNull;
      final walk = street == null
          ? null
          : '${_verb(street.mode)} ${formatDuration(street.duration.toDouble())}';
      if (next == null) {
        return (
          Icons.subdirectory_arrow_right,
          TextSpan(
            text: walk == null
                ? "Then you've arrived at ${controller.destinationName}"
                : 'Then ${walk.toLowerCase()} to ${controller.destinationName}',
          ),
        );
      }
      final leaves = next.departureTime;
      return (
        Icons.subdirectory_arrow_right,
        TextSpan(
          children: [
            TextSpan(
              text: walk == null
                  ? 'Then change to '
                  : 'Then ${walk.toLowerCase()} to ',
            ),
            _badgeSpan(next.route),
            if (leaves != null) TextSpan(text: ' · ${at(leaves)}'),
          ],
        ),
      );
    }

    /// The ride [ride]: how many stops it stops at after boarding, to where.
    InlineSpan rideOn(int ride) {
      final c = chain.rides[ride];
      final leg =
          c.legTaken(controller.fetched.elementAtOrNull(ride)) ?? c.ride;
      final stops = leg.stops.skip(1).where((s) => !s.skipped).length;
      return TextSpan(
        text:
            'Then ride ${stops == 1 ? '1 stop' : '$stops stops'} to '
            '${c.ride.alighting.stop.name}',
      );
    }

    switch (controller.state) {
      case GoState.idle:
      case GoState.waitingToLeave:
      case GoState.transferring:
        // Waiting to leave, the number is the time to leave, and the rest as on the
        // way: the walk, and the time to spare at the stop as it would be now.
        final beforeLeaving = controller.state == GoState.waitingToLeave;
        final legIndex = controller.leg;
        final street = legIndex == null
            ? null
            : journey.legs[legIndex] as StreetLeg?;
        final mode = street?.mode ?? controller.access?.mode ?? 'walking';
        final left = _streetLeft(controller, street, now);
        final destination = ride == null;
        final name = destination
            ? controller.destinationName
            : choice!.ride.boarding.stop.name;
        final until = switch (bubble) {
          GoMinutes(:final minutes) || GoLeave(:final minutes) => minutes,
          _ => null,
        };
        final secondsUntil = destination
            ? chain.arrival?.difference(now).inSeconds
            : leavesAt?.difference(now).inSeconds;
        final spare = secondsUntil == null
            ? null
            : spareMinutes(secondsUntil - left.seconds);
        final walkText =
            '${formatDuration(left.seconds.toDouble())} '
            '${_noun(mode)}'
            '${left.meters == null ? '' : ' · ${formatDistance(left.meters!, units: units)}'}';
        final arrival = chain.arrival;
        final track = TransferTrack(
          stop: secondsUntil == null || secondsUntil <= 0
              ? 1
              : left.seconds / secondsUntil,
          color: rideColor,
          vehicle: destination
              ? null
              : vehicleIcon(choice!.route?.kind ?? VehicleKind.other),
          short: !destination && spare != null && spare < 0,
          walked: left.done,
          leave: switch (controller.leaveAt) {
            final leave? =>
              1 -
                  (leave.difference(now).inSeconds / _waitWindow.inSeconds)
                      .clamp(0.0, 1.0),
            null => null,
          },
        );
        return GoView._(
          lead: Icon(streetIcon(mode), color: rider),
          title: '${_verb(mode)} to $name',
          sub: beforeLeaving
              ? 'Leave in'
              : destination
              ? 'Arrive in'
              : departed != null && next == null
              ? (departed.nextUnknown ? 'left' : 'No more departures today')
              : 'leaves in',
          subLead: next == null ? null : 'Next',
          subBadge: beforeLeaving ? null : badge,
          number: minutes(until),
          // The time to leave isn't a vehicle's time: never in the live color.
          numberColor: !destination && !beforeLeaving && nextRealtime
              ? live
              : null,
          facts: destination
              ? TextSpan(text: arrival == null ? '' : 'Arrive ${at(arrival)}')
              : beforeLeaving && leavesAt != null
              ? TextSpan(
                  children: [
                    const TextSpan(text: 'for the '),
                    _badgeSpan(choice!.route),
                    const TextSpan(text: ' at '),
                    TextSpan(
                      text: at(leavesAt),
                      style: TextStyle(
                        fontWeight: FontWeight.w600,
                        color: nextRealtime ? live : scheme.onSurface,
                      ),
                    ),
                    TextSpan(
                      text:
                          ' · ${formatDuration(left.seconds.toDouble())} '
                          '${_noun(mode)}',
                    ),
                  ],
                )
              : leaving(choice!),
          bar: GoTrackBar(track: track),
          track: track,
          street: (mode: mode, seconds: left.seconds),
          labels: (
            left: TextSpan(
              text: walkText,
              style: TextStyle(color: rider),
            ),
            right: destination || spare == null
                ? const TextSpan()
                : spare < 0
                ? TextSpan(
                    text: '${-spare} min short',
                    style: TextStyle(color: scheme.error),
                  )
                : TextSpan(
                    text: '$spare min to spare',
                    style: TextStyle(color: live),
                  ),
          ),
          then: destination
              ? TextSpan(
                  text: arrival == null
                      ? controller.destinationName
                      : 'Arrive at ${controller.destinationName} at ${at(arrival)}',
                )
              : rideOn(ride),
          thenIcon: Icons.subdirectory_arrow_right,
          offset: offset,
        );
      case GoState.waiting:
        final c = choice!;
        final secondsUntil = leavesAt?.difference(now).inSeconds;
        // Later departures that can be made, as the line under the bar lists them.
        final others = [
          for (final (i, d) in c.departures.indexed)
            if (i != c.index &&
                i != departed?.next &&
                c.catchable[i] &&
                d.departure.isAfter(leavesAt ?? now))
              d,
        ].take(2).toList();
        final track = WaitTrack(
          vehicle: secondsUntil == null
              ? 0
              : 1 - (secondsUntil / _waitWindow.inSeconds).clamp(0.0, 1.0),
          color: rideColor,
          icon: vehicleIcon(c.route?.kind ?? VehicleKind.other),
        );
        return GoView._(
          lead: const Icon(Icons.timer_outlined),
          title: 'Wait at ${c.ride.boarding.stop.name}',
          sub: departed == null
              ? '${c.headsign ?? ''} arrives in'.trimLeft()
              : next == null
              ? (departed.nextUnknown ? 'left' : 'No more departures today')
              : 'arrives in',
          subLead: next == null ? null : 'Next',
          subBadge: badge,
          number: minutes((bubble as GoMinutes?)?.minutes),
          numberColor: nextRealtime ? live : null,
          facts: leaving(c),
          bar: GoTrackBar(track: track),
          track: track,
          labels: null,
          then: others.isEmpty
              ? rideOn(ride!)
              : TextSpan(
                  children: [
                    const TextSpan(text: 'or '),
                    for (final (n, d) in others.indexed) ...[
                      if (n > 0) const TextSpan(text: ' · '),
                      _badgeSpan(d.route ?? c.ride.route),
                      TextSpan(
                        text:
                            ' ${math.max(0, d.departure.difference(now).inMinutes)} min',
                        style: TextStyle(
                          fontWeight: FontWeight.w600,
                          color: d.realtime ? live : null,
                        ),
                      ),
                    ],
                  ],
                ),
          thenIcon: others.isEmpty ? Icons.subdirectory_arrow_right : null,
          offset: offset,
        );
      case GoState.riding:
        final c = choice!;
        final leg =
            c.legTaken(controller.fetched.elementAtOrNull(ride!)) ?? c.ride;
        final served = [
          for (final s in leg.stops.skip(1))
            if (!s.skipped) s,
        ];
        final stopsLeft = controller.stopsLeft;
        final passed = stopsLeft == null
            ? 0
            : (served.length - stopsLeft).clamp(0, served.length);
        final arrival = c.arrival;
        final minutesLeft = arrival == null
            ? null
            : Countdown.at(arrival, now: now).minutesUntil;
        final number = switch (bubble) {
          GoStops(stops: 1) => const TextSpan(text: 'Next stop'),
          GoStops(:final stops) => TextSpan(
            children: [
              TextSpan(text: '$stops'),
              TextSpan(
                text: ' stops',
                style: theme.textTheme.titleLarge?.copyWith(
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
          GoMinutes(minutes: final m) ||
          GoLeave(minutes: final m) => minutes(m),
          null => const TextSpan(text: '–'),
        };
        final scheduled =
            c.departure?.scheduledArrival ?? c.ride.alighting.scheduledArrival;
        final next = passed < served.length ? served[passed] : null;
        final last = passed > 0 ? served[passed - 1] : null;
        final (thenIcon, then) = after(ride);
        // Without the stops of the departure taken, evenly, the rider at the start.
        final timeline =
            controller.rideTimeline ??
            (
              ticks: [
                for (var i = 1; i <= served.length; i++) i / served.length,
              ],
              passed: 0,
              you: 0.0,
            );
        final track = RideTrack(
          ticks: timeline.ticks,
          passed: timeline.passed,
          you: timeline.you,
          color: rideColor,
        );
        return GoView._(
          lead: RouteBadge(route: c.route),
          title: c.headsign ?? c.route?.name ?? '',
          sub: 'Get off at ${c.ride.alighting.stop.name} in',
          subBadge: null,
          number: number,
          numberColor: null,
          facts: TextSpan(
            children: [
              if (minutesLeft != null && bubble is GoStops)
                TextSpan(text: '$minutesLeft min · '),
              if (arrival != null) ...[
                // Live, from the rider's progress or real-time data, against the
                // timetable; the timetable's own time plain.
                if (c.arrivalSource.live &&
                    scheduled != null &&
                    at(scheduled) != at(arrival)) ...[
                  TextSpan(
                    text: at(scheduled),
                    style: const TextStyle(
                      decoration: TextDecoration.lineThrough,
                    ),
                  ),
                  const TextSpan(text: ' '),
                ],
                TextSpan(
                  text: at(arrival),
                  style: TextStyle(
                    fontWeight: FontWeight.w600,
                    color: c.arrivalSource.live ? live : scheme.onSurface,
                  ),
                ),
              ],
            ],
          ),
          bar: GoTrackBar(track: track),
          track: track,
          labels: (
            left: stopsLeft == 1 && last != null
                ? TextSpan(text: 'Passed ${last.stop.name}')
                : next == null || stopsLeft == null
                ? const TextSpan()
                : TextSpan(text: 'Next ${next.stop.name}'),
            right: TextSpan(text: c.ride.alighting.stop.name),
          ),
          then: then,
          thenIcon: thenIcon,
          offset: offset,
        );
      case GoState.arrived:
        final arrived = controller.arrivedAt ?? now;
        final started = controller.startedAt ?? journey.departure;
        final planned = chain.arrival ?? journey.arrival;
        final early = (planned.difference(arrived).inSeconds / 60).round();
        final rides = journey.rides.length;
        final ends = arrived.add(arrivedTimeout);
        return GoView._(
          lead: Icon(Icons.check_circle, color: live),
          title: "You've arrived",
          sub: controller.destinationName,
          subBadge: null,
          number: TextSpan(text: at(arrived)),
          numberColor: null,
          facts: TextSpan(
            children: [
              if (early != 0)
                TextSpan(
                  text: early > 0
                      ? '$early min early · '
                      : '${-early} min late · ',
                  style: TextStyle(color: early > 0 ? live : scheme.error),
                ),
              TextSpan(
                text:
                    '${formatDuration(arrived.difference(started).inSeconds.toDouble())} '
                    'door to door',
              ),
            ],
          ),
          bar: SizedBox(
            height: GoTrackBar.barHeight,
            child: Center(
              child: JourneyTimeline(
                journey: journey,
                chain: chain,
                axis: TimelineAxis(chain.departure, planned),
                height: 14,
              ),
            ),
          ),
          labels: (
            left: TextSpan(
              text: [
                rides == 1 ? '1 ride' : '$rides rides',
                ?streetTime(journey),
              ].join(' · '),
            ),
            right: TextSpan(text: '${at(started)} – ${at(arrived)}'),
          ),
          then: TextSpan(text: 'Go mode ends by itself at ${at(ends)}'),
          thenIcon: Icons.timer_outlined,
          offset: offset,
        );
    }
  }

  /// How long a wait the vehicle's mark on the bar spans, from its start to the stop;
  /// and waiting to leave, the bubble's ring, up to the time to leave.
  static const _waitWindow = Duration(minutes: 10);

  /// Before the title: what the rider is doing, or the ride's badge.
  final Widget lead;
  final String title;

  /// What the number counts down to, after [subBadge] if there is one, and before
  /// that [subLead], as "Next" before the badge once the departure has left.
  final String sub;
  final String? subLead;
  final Widget? subBadge;
  final InlineSpan number;
  final Color? numberColor;

  /// What's beside the number: the time it counts down to, and how it runs.
  final InlineSpan facts;
  final Widget bar;

  /// What [bar] shows, while it's go mode's bar ([GoTrackBar]): not once arrived.
  final GoTrack? track;

  /// On the streets: how the rider goes, and the time left of it.
  final ({String mode, int seconds})? street;

  /// The bar's labels, at its start and end; null for none, as while waiting, when
  /// the line they'd take is left out and the top is shorter
  /// ([GoHeroMetrics.heightFor]).
  final ({InlineSpan left, InlineSpan right})? labels;

  /// The line under the bar, when go mode has nothing to tell.
  final InlineSpan then;
  final IconData? thenIcon;
  final int? offset;

  /// Clock times in the trip's time zone, as [context] writes them.
  String Function(DateTime) clockOf(BuildContext context) =>
      (t) => clock(context, t, utcOffset: offset);
}

/// [route]'s badge in a line of text, in its middle: as large as a badge, as the
/// text's scale makes it ([RouteBadge] at no scale, scaled with the text).
InlineSpan _badgeSpan(TransitRoute? route) => WidgetSpan(
  alignment: PlaceholderAlignment.middle,
  child: MediaQuery.withNoTextScaling(child: RouteBadge(route: route)),
);

/// How tall a line of text in [style] is with a route's badge, [badge] tall, in it
/// ([_badgeSpan]), as the line under the bar has them: the badge sits in the line's
/// middle, and may reach above and below the text.
double _badgeLine(BuildContext context, TextStyle? style, double badge) {
  final painter =
      TextPainter(
          text: TextSpan(
            style: DefaultTextStyle.of(context).style.merge(style),
            children: const [
              TextSpan(text: 'or '),
              WidgetSpan(
                alignment: PlaceholderAlignment.middle,
                child: SizedBox.shrink(),
              ),
            ],
          ),
          textDirection: Directionality.of(context),
          textScaler: MediaQuery.textScalerOf(context),
        )
        ..setPlaceholderDimensions([
          PlaceholderDimensions(
            size: Size(24, badge),
            alignment: PlaceholderAlignment.middle,
          ),
        ])
        ..layout();
  final height = painter.height;
  painter.dispose();
  return height;
}

/// "Walk", "Cycle" or "Go", for going on the streets by [mode].
String _verb(String mode) => switch (mode) {
  'cycling' => 'Cycle',
  'wheelchair' => 'Go',
  _ => 'Walk',
};

/// "walk", "ride" or "roll", for how long the rider has left by [mode].
String _noun(String mode) => switch (mode) {
  'cycling' => 'ride',
  'wheelchair' => 'roll',
  _ => 'walk',
};

/// How much is left of [street], the leg on the streets the rider is on ([streetLeft]):
/// all of it where progress along it isn't known. With no leg, nothing.
({int seconds, double? meters, double done}) _streetLeft(
  GoController controller,
  StreetLeg? street,
  DateTime now,
) {
  if (street == null) return (seconds: 0, meters: null, done: 0);
  final left = streetLeft(street, controller.lastFix, now);
  return (seconds: left.seconds, meters: left.meters, done: left.done ?? 0);
}
