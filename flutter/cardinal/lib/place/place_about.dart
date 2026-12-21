/// What a place's card shows from Wikimedia ([Wikimedia]), low on the card after
/// Details: "About", its Wikipedia article's summary with a link to the article, and an
/// entry to "Facts about this place" when its Wikidata entity has enough of them
/// ([WikiFacts.populated]).
///
/// | Lookup ([PlaceWiki])           | About                          | Facts entry          |
/// |--------------------------------|--------------------------------|----------------------|
/// | none (no tag, offline, or no   | none                           | none                 |
/// | Wikimedia)                     |                                |                      |
/// | under way                      | the title over [WikiSkeleton]  | none                 |
/// | done, with a summary           | the summary, then "Wikipedia ↗" | if populated        |
/// | done, no summary               | none                           | if populated         |
/// | failed or timed out            | none                           | none                 |
///
/// The skeleton is shaped like four lines of the summary and its link, so a summary of
/// about that length lands without moving anything; one longer or shorter moves only
/// what's below it, the footer. Nothing ever says it's loading.
library;

import 'package:material_ui/material_ui.dart';

import 'link_opener.dart';
import 'place_section.dart';
import 'wiki_facts.dart';
import 'wikimedia.dart';

/// Where a card's Wikimedia lookup is.
@immutable
class PlaceWiki {
  /// Under way: the skeleton shows.
  const PlaceWiki.loading() : loading = true, about = null;

  /// Done: [about] shows, or nothing if it's empty.
  const PlaceWiki.done(WikiAbout this.about) : loading = false;

  final bool loading;
  final WikiAbout? about;
}

/// The summary lines are cut at this many, the rest a tap away in the article.
const _summaryLines = 6;

/// The card's sections from [wiki]: About, then the facts entry, each null if it's not
/// shown (see the library's documentation).
({PlaceSection? about, PlaceSection? facts}) wikiSections(
  PlaceWiki? wiki, {
  required VoidCallback onFacts,
}) {
  if (wiki == null) return (about: null, facts: null);
  if (wiki.loading) {
    return (
      about: const PlaceSection(
        key: ValueKey('about'),
        title: 'About',
        child: WikiSkeleton(),
      ),
      facts: null,
    );
  }
  final about = wiki.about!;
  return (
    about: about.summary == null
        ? null
        : PlaceSection(
            key: const ValueKey('about'),
            title: 'About',
            child: _Summary(summary: about.summary!),
          ),
    facts: about.facts?.populated ?? false
        ? PlaceSection(
            key: const ValueKey('facts'),
            padded: false,
            child: PlaceRow(
              icon: Icons.fact_check_outlined,
              value: 'Facts about this place',
              note: 'Wikidata',
              onTap: onFacts,
            ),
          )
        : null,
  );
}

/// The line height of the summary's text.
const _lineHeight = 1.45;

/// The article's summary, then a link to it.
class _Summary extends StatelessWidget {
  const _Summary({required this.summary});

  final WikiSummary summary;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final link = _linkStyle(theme);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          summary.text,
          key: const ValueKey('wikipedia summary'),
          locale: Locale(summary.language.split('-').first),
          maxLines: _summaryLines,
          overflow: TextOverflow.ellipsis,
          style: theme.textTheme.bodyMedium?.copyWith(height: _lineHeight),
        ),
        const SizedBox(height: 6),
        Semantics(
          link: true,
          child: InkWell(
            borderRadius: BorderRadius.circular(4),
            onTap: () => openPlaceLink(summary.uri),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Text('Wikipedia', style: link),
                const SizedBox(width: 4),
                Icon(Icons.open_in_new, size: 14, color: link?.color),
              ],
            ),
          ),
        ),
      ],
    );
  }
}

TextStyle? _linkStyle(ThemeData theme) => theme.textTheme.bodySmall?.copyWith(
  fontSize: 13,
  height: 1.4,
  fontWeight: FontWeight.w500,
  color: theme.colorScheme.primary,
);

/// Where a summary is coming: four lines of text and a short one for its link, in
/// muted bars a soft light sweeps across (still, if the device asks for less motion).
class WikiSkeleton extends StatefulWidget {
  const WikiSkeleton({super.key});

  /// How wide each line of text is, of the whole.
  static const lines = [1.0, 0.94, 0.97, 0.58];

  @override
  State<WikiSkeleton> createState() => _WikiSkeletonState();
}

class _WikiSkeletonState extends State<WikiSkeleton>
    with SingleTickerProviderStateMixin {
  late final _sweep = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 1400),
  );

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (MediaQuery.disableAnimationsOf(context)) {
      _sweep
        ..stop()
        ..value = 0;
    } else if (!_sweep.isAnimating) {
      _sweep.repeat();
    }
  }

  @override
  void dispose() {
    _sweep.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scaler = MediaQuery.textScalerOf(context);
    final body = theme.textTheme.bodyMedium?.fontSize ?? 14;
    final link = _linkStyle(theme);
    final linkSize = link?.fontSize ?? 13;
    final ink = theme.colorScheme.onSurface;
    // The base a little darker in the dark, where the same alpha reads fainter.
    final dark = theme.brightness == Brightness.dark;
    final painter = _SkeletonPainter(
      sweep: _sweep,
      base: ink.withValues(alpha: dark ? 0.12 : 0.07),
      light: ink.withValues(alpha: dark ? 0.2 : 0.13),
      line: scaler.scale(body * _lineHeight),
      bar: scaler.scale(body * 0.75),
      gap: 6,
      linkLine: scaler.scale(linkSize * (link?.height ?? 1.4)),
      linkBar: scaler.scale(linkSize * 0.75),
      linkWidth: scaler.scale(84),
      directionality: Directionality.of(context),
    );
    return ExcludeSemantics(
      child: SizedBox(
        key: const ValueKey('wiki skeleton'),
        height: painter.height,
        width: double.infinity,
        child: CustomPaint(painter: painter),
      ),
    );
  }
}

/// [WikiSkeleton]'s bars: one per line, centered in it, and the link's.
class _SkeletonPainter extends CustomPainter {
  _SkeletonPainter({
    required this.sweep,
    required this.base,
    required this.light,
    required this.line,
    required this.bar,
    required this.gap,
    required this.linkLine,
    required this.linkBar,
    required this.linkWidth,
    required this.directionality,
  }) : super(repaint: sweep);

  final Animation<double> sweep;
  final Color base;
  final Color light;
  final double line;
  final double bar;
  final double gap;
  final double linkLine;
  final double linkBar;
  final double linkWidth;
  final TextDirection directionality;

  double get height => line * WikiSkeleton.lines.length + gap + linkLine;

  @override
  void paint(Canvas canvas, Size size) {
    final rtl = directionality == TextDirection.rtl;
    // A band of light a third as wide as the card, crossing it and a little beyond.
    final t = sweep.value;
    final center = -0.4 + 1.8 * t;
    final paint = Paint()
      ..shader = LinearGradient(
        colors: [base, light, base],
        stops: [
          (center - 0.2).clamp(0.0, 1.0),
          center.clamp(0.0, 1.0),
          (center + 0.2).clamp(0.0, 1.0),
        ],
      ).createShader(Offset.zero & size);
    final radius = Radius.circular(bar / 2.5);
    void barAt(double top, double height, double width) {
      final left = rtl ? size.width - width : 0.0;
      canvas.drawRRect(
        RRect.fromLTRBR(left, top, left + width, top + height, radius),
        paint,
      );
    }

    for (final (i, fraction) in WikiSkeleton.lines.indexed) {
      barAt(i * line + (line - bar) / 2, bar, size.width * fraction);
    }
    final linkTop = WikiSkeleton.lines.length * line + gap;
    barAt(linkTop + (linkLine - linkBar) / 2, linkBar, linkWidth);
  }

  @override
  bool shouldRepaint(_SkeletonPainter old) =>
      old.base != base ||
      old.light != light ||
      old.line != line ||
      old.linkLine != linkLine ||
      old.directionality != directionality;
}
