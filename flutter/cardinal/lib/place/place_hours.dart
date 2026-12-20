/// A place's hours as the sheet's Hours section draws them: a week of bars, so split
/// shifts, late nights and the day off read as a shape without reading seven lines.
///
/// | [PlaceHours]                 | Drawn as                                         |
/// |------------------------------|--------------------------------------------------|
/// | not read ([PlaceHours.parsed] null) | the tag as written, beside a clock icon   |
/// | open every minute of the week | one line: Open 24 hours                         |
/// | anything else                | current status, then on tap a row a day with    |
/// |                              | bars over the hours any day is open, and its     |
/// |                              | times in words ("Closed" for a day off); under  |
/// |                              | them an axis of the first, middle and last hour  |
///
/// Where the chart doesn't fit, the times take its space and may wrap.
/// Today's row is emphasized: its name and times in the body color and bold, its bars
/// in the accent, and a line across its track at [HoursWeek.now] if that's within the
/// axis.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoButton, CupertinoIcons;
import 'package:material_ui/material_ui.dart';

import '../directions/route_source.dart' show DirectionsScope;
import '../directions/transit_sheet.dart' show liveColor, warningColors;
import '../ui/adaptive.dart';
import '../ui/app_visibility.dart';
import 'opening_hours.dart';
import 'place_section.dart';

/// One opening-hours summary. The full week is only built on demand.
class HoursDisclosure extends StatefulWidget {
  const HoursDisclosure({super.key, required this.hours});

  final PlaceHours hours;

  @override
  State<HoursDisclosure> createState() => _HoursDisclosureState();
}

class _HoursDisclosureState extends State<HoursDisclosure> {
  final _controller = ExpansibleController();
  Timer? _minute;
  late final AppLifecycleListener _visibility;

  @override
  void initState() {
    super.initState();
    _visibility = watchAppVisibility(_refresh);
    _schedule();
  }

  void _schedule() {
    _minute?.cancel();
    final parsed = widget.hours.parsed;
    if (!appVisible || parsed == null || parsed.alwaysOpen) return;
    final now = DirectionsScope.of(context).clock();
    _minute = Timer(
      const Duration(minutes: 1) -
          Duration(seconds: now.second, milliseconds: now.millisecond),
      _refresh,
    );
  }

  void _refresh() {
    _schedule();
    if (appVisible) setState(() {});
  }

  @override
  void didUpdateWidget(HoursDisclosure oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.hours.raw != widget.hours.raw) _schedule();
  }

  @override
  void dispose() {
    _minute?.cancel();
    _visibility.dispose();
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final hours = widget.hours;
    final parsed = hours.parsed;
    final now = DirectionsScope.of(context).clock();
    final checked = hours.checked;
    final note = checked == null ? null : _Checked(month: checked, now: now);
    final status = parsed == null
        ? TextSpan(text: hours.raw)
        : _summary(context, parsed.statusAt(now), now);
    final summary = Text.rich(status, style: theme.textTheme.bodyMedium);
    if (parsed == null || parsed.alwaysOpen) {
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 8),
        child: Wrap(
          spacing: 12,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            if (parsed == null)
              Row(
                children: [
                  Icon(
                    Icons.schedule,
                    size: 20,
                    color: theme.colorScheme.onSurfaceVariant,
                  ),
                  const SizedBox(width: 10),
                  Expanded(child: summary),
                ],
              )
            else
              summary,
            ?note,
          ],
        ),
      );
    }

    final ios = isCupertinoOf(context);
    final reduced =
        MediaQuery.disableAnimationsOf(context) ||
        View.of(context).platformDispatcher.accessibilityFeatures.reduceMotion;
    return Expansible(
      controller: _controller,
      maintainState: false,
      animationStyle: reduced ? AnimationStyle.noAnimation : null,
      headerBuilder: (context, animation) {
        final label = Row(
          children: [
            Flexible(child: summary),
            const SizedBox(width: 6),
            Transform.rotate(
              angle: math.pi * animation.value,
              child: Icon(
                ios ? CupertinoIcons.chevron_down : Icons.expand_more,
                size: ios ? 14 : 20,
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ],
        );
        return Semantics(
          label: 'Opening hours, ${status.toPlainText()}',
          excludeSemantics: true,
          onTap: _controller.toggle,
          expanded: _controller.isExpanded,
          button: true,
          child: ios
              ? CupertinoButton(
                  padding: EdgeInsets.zero,
                  minimumSize: const Size.square(44),
                  onPressed: _controller.toggle,
                  child: label,
                )
              : InkWell(
                  onTap: _controller.toggle,
                  child: ConstrainedBox(
                    constraints: const BoxConstraints(minHeight: 48),
                    child: label,
                  ),
                ),
        );
      },
      bodyBuilder: (context, animation) => Padding(
        padding: const EdgeInsets.only(bottom: 12),
        child: PlaceSection(
          first: true,
          title: 'Hours',
          aux: note,
          child: HoursWeek(hours: parsed, now: now),
        ),
      ),
    );
  }
}

TextSpan _summary(BuildContext context, HoursStatus status, DateTime now) {
  final (:head, :detail) = statusText(
    status,
    now,
    h24: MediaQuery.alwaysUse24HourFormatOf(context),
  );
  final theme = Theme.of(context);
  final color = switch (status.state) {
    HoursState.open || HoursState.alwaysOpen => liveColor(theme),
    HoursState.closingSoon => warningColors(theme).icon,
    HoursState.closed => theme.colorScheme.error,
  };
  return TextSpan(
    children: [
      TextSpan(
        text: head,
        style: TextStyle(color: color, fontWeight: FontWeight.w600),
      ),
      if (detail != null) TextSpan(text: ' · $detail'),
    ],
  );
}

/// "Checked Oct 2026", in green within a year of [now], with a check; older, muted
/// with a clock, as a mapper's check that may no longer hold.
class _Checked extends StatelessWidget {
  const _Checked({required this.month, required this.now});

  final DateTime month;
  final DateTime now;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final fresh = now.difference(month).inDays < 366;
    final style = theme.textTheme.bodySmall?.copyWith(
      color: fresh ? liveColor(theme) : theme.colorScheme.onSurfaceVariant,
    );
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(
          fresh ? Icons.verified_outlined : Icons.history,
          size: 14,
          color: style?.color,
        ),
        const SizedBox(width: 3),
        Flexible(child: Text('Checked ${monthYear(month)}', style: style)),
      ],
    );
  }
}

/// [hours] as the Hours section's content.
class HoursWeek extends StatelessWidget {
  const HoursWeek({super.key, required this.hours, required this.now});

  final OpeningHours hours;

  /// The moment it is, on the place's wall clock.
  final DateTime now;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final h24 = MediaQuery.alwaysUse24HourFormatOf(context);
    final (lo, hi) = _axis(hours);
    final today = now.weekday - 1;
    final nowMinute = now.hour * 60 + now.minute;
    final rowHeight = MediaQuery.textScalerOf(context).scale(24);
    final small = theme.textTheme.bodySmall;
    TextStyle? dayStyle(bool isToday) => isToday
        ? small?.copyWith(
            color: theme.colorScheme.onSurface,
            fontWeight: FontWeight.w600,
          )
        : small?.copyWith(color: theme.colorScheme.onSurfaceVariant);
    Widget cell(Widget child, {Alignment align = Alignment.centerLeft}) =>
        ConstrainedBox(
          constraints: BoxConstraints(minHeight: rowHeight),
          child: Align(alignment: align, child: child),
        );
    final mid = (lo + hi) ~/ 120 * 60;
    final axisStyle = theme.textTheme.labelSmall?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
      fontSize: 10,
    );
    final times = [
      for (final day in hours.days)
        day.isEmpty
            ? 'Closed'
            : day.map((s) => spanText(s, h24: h24)).join(', '),
    ];
    final first = hoursClock(lo, h24: h24);
    final middle = hoursClock(mid, h24: h24);
    final last = hoursClock(hi, h24: h24);
    double width(String label, TextStyle? style) => TextPainter.computeWidth(
      text: TextSpan(text: label, style: style),
      textDirection: Directionality.of(context),
      textScaler: MediaQuery.textScalerOf(context),
    ).ceilToDouble();
    double widest(List<String> labels) => [
      for (final (day, label) in labels.indexed)
        width(label, dayStyle(day == today)),
    ].reduce(math.max);
    const gap = 10.0;
    final namesWidth = widest(weekdayNames);
    final timesWidth = widest(times);
    final startWidth = width(first, axisStyle);
    final endWidth = width(last, axisStyle);
    final halfMiddle = width(middle, axisStyle) / 2;
    return LayoutBuilder(
      builder: (context, constraints) {
        final track = constraints.maxWidth - namesWidth - timesWidth - 2 * gap;
        // Keep the ends before the middle. For a one-hour range the middle
        // rounds down to the start, so it must not get a second label.
        final chart = track >= startWidth + endWidth + gap;
        final x = (mid - lo) / (hi - lo) * track;
        final showMiddle =
            x >= startWidth + halfMiddle + gap &&
            track - x >= endWidth + halfMiddle + gap;
        return Table(
          columnWidths: {
            0: FixedColumnWidth(namesWidth),
            1: const FlexColumnWidth(),
            if (chart) 2: FixedColumnWidth(timesWidth),
          },
          defaultVerticalAlignment: TableCellVerticalAlignment.middle,
          children: [
            for (var d = 0; d < 7; d++)
              TableRow(
                key: ValueKey('hours day $d'),
                children: [
                  cell(Text(weekdayNames[d], style: dayStyle(d == today))),
                  if (chart)
                    Padding(
                      padding: const EdgeInsets.symmetric(horizontal: gap),
                      child: SizedBox(
                        height: rowHeight,
                        child: CustomPaint(
                          painter: _TrackPainter(
                            spans: hours.days[d],
                            lo: lo,
                            hi: hi,
                            now:
                                d == today && lo <= nowMinute && nowMinute <= hi
                                ? nowMinute
                                : null,
                            today: d == today,
                            bar: d == today
                                ? theme.colorScheme.primary
                                : theme.colorScheme.outline.withValues(
                                    alpha: 0.55,
                                  ),
                            rule: theme.colorScheme.outlineVariant,
                            nowLine: theme.colorScheme.onSurface,
                          ),
                        ),
                      ),
                    ),
                  Padding(
                    padding: EdgeInsets.only(left: chart ? 0 : gap),
                    child: cell(
                      Text(
                        times[d],
                        textAlign: TextAlign.end,
                        style: dayStyle(d == today),
                      ),
                      align: Alignment.centerRight,
                    ),
                  ),
                ],
              ),
            if (chart)
              TableRow(
                children: [
                  const SizedBox(),
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: gap),
                    child: Stack(
                      children: [
                        Row(
                          mainAxisAlignment: MainAxisAlignment.spaceBetween,
                          children: [
                            Text(first, style: axisStyle),
                            Text(last, style: axisStyle),
                          ],
                        ),
                        if (showMiddle)
                          Positioned(
                            left: x,
                            child: FractionalTranslation(
                              translation: const Offset(-0.5, 0),
                              child: Text(middle, style: axisStyle),
                            ),
                          ),
                      ],
                    ),
                  ),
                  const SizedBox(),
                ],
              ),
          ],
        );
      },
    );
  }

  /// The hours the tracks cover, in minutes after midnight: from the hour of the
  /// earliest opening to the hour after the latest closing, which may pass midnight.
  static (int, int) _axis(OpeningHours hours) {
    final spans = hours.days.expand((d) => d).toList();
    if (spans.isEmpty) return (8 * 60, 20 * 60);
    final lo = spans.map((s) => s.start).reduce(math.min) ~/ 60 * 60;
    final hi = (spans.map((s) => s.end).reduce(math.max) + 59) ~/ 60 * 60;
    return (lo, math.max(hi, lo + 60));
  }
}

/// One day's track: a rule across, bars where it's open, and a line at [now].
class _TrackPainter extends CustomPainter {
  _TrackPainter({
    required this.spans,
    required this.lo,
    required this.hi,
    required this.now,
    required this.today,
    required this.bar,
    required this.rule,
    required this.nowLine,
  });

  final List<HoursSpan> spans;
  final int lo;
  final int hi;
  final int? now;
  final bool today;
  final Color bar;
  final Color rule;
  final Color nowLine;

  @override
  void paint(Canvas canvas, Size size) {
    final mid = size.height / 2;
    double x(int m) => (m - lo).clamp(0, hi - lo) / (hi - lo) * size.width;
    canvas.drawRect(
      Rect.fromLTWH(0, mid - 0.5, size.width, 1),
      Paint()..color = rule,
    );
    final thickness = today ? 10.0 : 8.0;
    for (final span in spans) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTRB(
            x(span.start),
            mid - thickness / 2,
            x(span.end),
            mid + thickness / 2,
          ),
          Radius.circular(thickness / 2),
        ),
        Paint()..color = bar,
      );
    }
    if (now case final now?) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTRB(x(now) - 1, 2, x(now) + 1, size.height - 2),
          const Radius.circular(1),
        ),
        Paint()..color = nowLine,
      );
    }
  }

  @override
  bool shouldRepaint(_TrackPainter old) =>
      old.spans != spans ||
      old.lo != lo ||
      old.hi != hi ||
      old.now != now ||
      old.today != today ||
      old.bar != bar ||
      old.rule != rule ||
      old.nowLine != nowLine;
}
