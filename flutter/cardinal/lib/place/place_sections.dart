/// Everything on a place's card below the glance, from its tags: the sections, in the
/// order the approved mocks give them, each absent when its tags are.
///
/// | Section          | From                                    | Shown when                 |
/// |------------------|-----------------------------------------|----------------------------|
/// | heads-up notes   | [headsUpNotes]                          | any                        |
/// | Next departures, | [transitSections]: a stop's departures  | a transit stop or station  |
/// | Routes here      | and routes (`place_departures.dart`)    | (see there)                |
/// | kind modules     | [kindModules]: view, connectors, fuel   | their tags are there       |
/// | Hours            | [PlaceHours.fromTags], as [HoursWeek]   | `opening_hours`            |
/// | Menu             | [menuOf]: diets, cuisine, drinks        | diets or drinks, or more   |
/// |                  |                                         | than one cuisine           |
/// | Good to know     | [goodToKnow], then [paymentMethods]     | any of either              |
/// | Contact          | [contactLinks]: rows, then social chips | any                        |
/// | Details          | [detailsOf], lengths in the reader's units | any                     |
/// | About            | [wikiSections]: the Wikipedia summary,  | while it's looked up, then |
/// |                  | or its skeleton while it's on its way   | if there's a summary       |
/// | facts entry      | [wikiSections]: "Facts about this place" | the Wikidata entity is    |
/// |                  |                                         | [WikiFacts.populated]      |
/// | the ask          | [sparselyMapped]                        | sparse, once [settled]     |
/// | footer           | where it's from, Fix something, All tags | any tags, once [settled]  |
///
/// Until [settled] (the geocoder's fuller copy of a map pin is on its way), a line in
/// the footer's place says more is coming.
///
/// About and the facts entry come last of the sections, so a summary arriving, or a
/// lookup coming to nothing, moves only the footer below them.
///
/// The departures load after the card opens; their skeleton has their rows' height
/// (`place_departures.dart`).
library;

import 'package:material_ui/material_ui.dart';

import '../directions/transit_sheet.dart' show liveColor, warningColors;
import '../store/store.dart';
import '../ui/adaptive.dart';
import '../units.dart';
import 'kinds.dart';
import 'link_opener.dart';
import 'opening_hours.dart';
import 'place_about.dart';
import 'place_departures.dart';
import 'place_hours.dart';
import 'place_links.dart';
import 'place_modules.dart';
import 'place_section.dart';
import 'place_tags.dart';
import 'wiki_facts.dart' show WikiFacts;

/// The sections of [place]'s card below the glance.
class PlaceSections extends StatelessWidget {
  const PlaceSections({
    super.key,
    required this.place,
    required this.now,
    required this.units,
    required this.settled,
    required this.onAllTags,
    this.wiki,
    this.onFacts,
    this.transit = const [],
  });

  /// The place as it's known now: the geocoder's fuller copy once it's arrived.
  final Place place;

  /// The moment it is, on the place's wall clock.
  final DateTime now;

  /// How to measure heights: [UnitSystem.metric] or [UnitSystem.imperial].
  final UnitSystem units;

  /// Whether all there is to know of the place has arrived: if not, the footer waits.
  final bool settled;

  /// Opens "All tags".
  final VoidCallback onAllTags;

  /// Where the place's Wikimedia lookup is, or null if there's none.
  final PlaceWiki? wiki;

  /// Opens "Facts about this place".
  final VoidCallback? onFacts;

  /// A stop's or station's departures and routes ([transitSections]), right after the
  /// heads-up notes.
  final List<PlaceSection> transit;

  @override
  Widget build(BuildContext context) {
    final tags = place.tags;
    final wiki = wikiSections(this.wiki, onFacts: onFacts ?? () {});
    final sections = <Widget>[
      if (headsUpNotes(tags) case final notes when notes.isNotEmpty)
        PlaceSection(
          key: const ValueKey('heads-up'),
          flat: true,
          card: false,
          child: _HeadsUp(notes: notes),
        ),
      ...transit,
      ...kindModules(tags),
      if (PlaceHours.fromTags(tags) case final hours?)
        PlaceSection(
          key: const ValueKey('hours'),
          title: 'Hours',
          aux: hours.checked == null
              ? null
              : _Checked(month: hours.checked!, now: now),
          child: HoursWeek(hours: hours, now: now),
        ),
      ?_menu(tags),
      ?_goodToKnow(tags),
      ?_contact(tags),
      ?_details(tags),
      ?wiki.about,
      ?wiki.facts,
    ];
    final footer = <Widget>[
      if (!settled)
        const _Pending()
      else if (tags.isNotEmpty) ...[
        if (place.kind == 'poi' && sparselyMapped(tags))
          PlaceSection(
            key: const ValueKey('ask'),
            flat: true,
            card: false,
            child: _Ask(place: place),
          ),
        _Footer(place: place, now: now, onAllTags: onAllTags),
      ],
    ];
    if (sections.isEmpty && footer.isEmpty) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 0, 16, 40),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (final (i, section) in sections.indexed)
            i == 0 && section is PlaceSection
                ? PlaceSection(
                    key: section.key,
                    title: section.title,
                    aux: section.aux,
                    card: section.card,
                    padded: section.padded,
                    flat: section.flat,
                    first: true,
                    child: section.child,
                  )
                : section,
          ...footer,
        ],
      ),
    );
  }

  static PlaceSection? _menu(Map<String, String> tags) {
    final menu = menuOf(tags);
    final cuisines = cuisineLabels(tags);
    if (menu.diets.isEmpty && menu.drinks.isEmpty && cuisines.length <= 1) {
      return null;
    }
    String sentence(List<String> items) {
      final text = items.join(', ');
      return text.isEmpty ? text : text[0].toUpperCase() + text.substring(1);
    }

    return PlaceSection(
      key: const ValueKey('menu'),
      title: 'Menu',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (menu.diets.isNotEmpty)
            PlacePills(
              children: [
                for (final diet in menu.diets)
                  switch (diet.availability) {
                    DietAvailability.no => PlacePill(
                      label: diet.label,
                      struck: true,
                    ),
                    DietAvailability.only => PlacePill(
                      label: 'All ${diet.label.toLowerCase()}',
                      icon: Icons.eco,
                      good: true,
                    ),
                    DietAvailability.limited => PlacePill(
                      label: '${diet.label}, limited',
                      icon: Icons.eco,
                      good: true,
                    ),
                    DietAvailability.yes => PlacePill(
                      label: diet.label,
                      icon: Icons.eco,
                      good: true,
                    ),
                  },
              ],
            ),
          if (cuisines.isNotEmpty)
            Padding(
              padding: EdgeInsets.only(top: menu.diets.isEmpty ? 0 : 8),
              child: PlaceLine(label: 'Serves', value: sentence(cuisines)),
            ),
          if (menu.drinks.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 8),
              child: PlaceLine(label: 'Drinks', value: menu.drinks.join(', ')),
            ),
        ],
      ),
    );
  }

  static PlaceSection? _goodToKnow(Map<String, String> tags) {
    final facts = goodToKnow(tags);
    final pays = paymentMethods(tags);
    if (facts.isEmpty && pays.isEmpty) return null;
    return PlaceSection(
      key: const ValueKey('good to know'),
      title: 'Good to know',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (facts.isNotEmpty) _Facts(facts: facts),
          if (pays.isNotEmpty)
            Padding(
              padding: EdgeInsets.only(top: facts.isEmpty ? 0 : 10),
              child: PlaceLine(label: 'Pay with', value: pays.join(', ')),
            ),
        ],
      ),
    );
  }

  static PlaceSection? _contact(Map<String, String> tags) {
    final links = contactLinks(tags);
    if (links.isEmpty) return null;
    final rows = links.where((l) => l.kind != LinkKind.social).toList();
    final socials = links.where((l) => l.kind == LinkKind.social).toList();
    return PlaceSection(
      key: const ValueKey('contact'),
      title: 'Contact',
      card: false,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (rows.isNotEmpty)
            _Card(
              child: PlaceRows(
                children: [
                  for (final link in rows)
                    PlaceRow(
                      icon: link.icon,
                      value: link.display,
                      note: link.label,
                      onTap: () => openPlaceLink(link.uri),
                    ),
                ],
              ),
            ),
          if (socials.isNotEmpty)
            Padding(
              padding: EdgeInsets.only(top: rows.isEmpty ? 0 : 8),
              child: Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [for (final link in socials) _SocialChip(link: link)],
              ),
            ),
        ],
      ),
    );
  }

  PlaceSection? _details(Map<String, String> tags) {
    final details = detailsOf(tags);
    if (details.isEmpty) return null;
    return PlaceSection(
      key: const ValueKey('details'),
      title: 'Details',
      padded: false,
      child: PlaceRows(
        children: [
          for (final detail in details)
            PlaceKeyValue(
              label: detail.label,
              value: switch (detail.meters) {
                final meters? => formatTaggedHeight(meters, units: units),
                null => detail.value,
              },
            ),
        ],
      ),
    );
  }
}

/// [child] in a grouped card on iOS, as it is elsewhere.
class _Card extends StatelessWidget {
  const _Card({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    if (!isCupertinoOf(context)) return child;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: groupedRowColor(context),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 2),
        child: child,
      ),
    );
  }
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

/// The heads-up notes, each in the warning or the plain fill.
class _HeadsUp extends StatelessWidget {
  const _HeadsUp({required this.notes});

  final List<HeadsUp> notes;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final warn = warningColors(theme);
    final plain = isCupertinoOf(context)
        ? groupedRowColor(context)
        : theme.colorScheme.surfaceContainerHighest;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (final (i, note) in notes.indexed)
          Container(
            margin: EdgeInsets.only(top: i == 0 ? 0 : 6),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: note.level == NoteLevel.warn ? warn.container : plain,
              borderRadius: BorderRadius.circular(12),
            ),
            child: Row(
              children: [
                Icon(
                  note.icon,
                  size: 22,
                  color: note.level == NoteLevel.warn
                      ? warn.onContainer
                      : theme.colorScheme.onSurface,
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        note.title,
                        style: theme.textTheme.bodyMedium?.copyWith(
                          fontWeight: FontWeight.w600,
                          color: note.level == NoteLevel.warn
                              ? warn.onContainer
                              : null,
                        ),
                      ),
                      if (note.detail != null)
                        Text(
                          note.detail!,
                          style: theme.textTheme.bodySmall?.copyWith(
                            color: note.level == NoteLevel.warn
                                ? warn.onContainer.withValues(alpha: 0.85)
                                : theme.colorScheme.onSurfaceVariant,
                          ),
                        ),
                    ],
                  ),
                ),
              ],
            ),
          ),
      ],
    );
  }
}

/// Good-to-know facts in two columns: what a place has with its icon in the accent,
/// what it partly has in the warning color, and what it doesn't muted, its icon struck
/// through.
class _Facts extends StatelessWidget {
  const _Facts({required this.facts});

  final List<Fact> facts;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        const gap = 12.0;
        final width = (constraints.maxWidth - gap) / 2;
        return Wrap(
          spacing: gap,
          runSpacing: 8,
          children: [
            for (final fact in facts)
              SizedBox(
                width: width,
                child: Semantics(
                  label: fact.detail == null
                      ? fact.label
                      : '${fact.label}, ${fact.detail}',
                  excludeSemantics: true,
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      _FactIcon(fact: fact),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              fact.label,
                              style: theme.textTheme.bodyMedium?.copyWith(
                                color: fact.state == FactState.no
                                    ? theme.colorScheme.onSurfaceVariant
                                    : null,
                              ),
                            ),
                            if (fact.detail != null)
                              Text(
                                fact.detail!,
                                style: theme.textTheme.bodySmall?.copyWith(
                                  color: theme.colorScheme.onSurfaceVariant,
                                ),
                              ),
                          ],
                        ),
                      ),
                    ],
                  ),
                ),
              ),
          ],
        );
      },
    );
  }
}

class _FactIcon extends StatelessWidget {
  const _FactIcon({required this.fact});

  final Fact fact;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final color = switch (fact.state) {
      FactState.yes => theme.colorScheme.primary,
      FactState.partly => warningColors(theme).icon,
      FactState.no => theme.colorScheme.onSurfaceVariant,
    };
    final icon = Icon(fact.icon, size: 19, color: color);
    if (fact.state != FactState.no || _negativeIcons.contains(fact.icon)) {
      return icon;
    }
    return CustomPaint(foregroundPainter: _StrikePainter(color), child: icon);
  }
}

/// Icons that say "not" already, which aren't struck through again.
final _negativeIcons = [
  Icons.not_accessible,
  Icons.event_busy,
  Icons.money_off,
];

/// A line struck from corner to corner over an icon.
class _StrikePainter extends CustomPainter {
  _StrikePainter(this.color);

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.drawLine(
      Offset(1, 1),
      Offset(size.width - 1, size.height - 1),
      Paint()
        ..color = color
        ..strokeWidth = 1.6
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(_StrikePainter old) => old.color != color;
}

/// A social account, as a chip that opens it.
class _SocialChip extends StatelessWidget {
  const _SocialChip({required this.link});

  final ContactLink link;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final radius = BorderRadius.circular(cupertino ? 15 : 8);
    return Semantics(
      link: true,
      child: Material(
        type: MaterialType.transparency,
        child: InkWell(
          borderRadius: radius,
          onTap: () => openPlaceLink(link.uri),
          child: Container(
            height: MediaQuery.textScalerOf(context).scale(30),
            padding: const EdgeInsets.symmetric(horizontal: 12),
            decoration: BoxDecoration(
              borderRadius: radius,
              color: cupertino
                  ? theme.colorScheme.onSurface.withValues(alpha: 0.08)
                  : null,
              border: cupertino
                  ? null
                  : Border.all(color: theme.colorScheme.outlineVariant),
            ),
            child: Center(
              widthFactor: 1,
              child: Text(
                link.label,
                semanticsLabel: '${link.label}, ${link.display}',
                style: theme.textTheme.bodySmall?.copyWith(
                  fontWeight: FontWeight.w500,
                  color: cupertino
                      ? theme.colorScheme.primary
                      : theme.colorScheme.onSurfaceVariant,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Values that make a place one that serves food, for how the ask is worded.
const _food = {
  'restaurant',
  'cafe',
  'fast_food',
  'bar',
  'pub',
  'biergarten',
  'food_court',
  'ice_cream',
};

/// The one invitation a sparse place's card makes: to add what's missing to
/// OpenStreetMap, in its editor if the element is known, else as a note there.
class _Ask extends StatelessWidget {
  const _Ask({required this.place});

  final Place place;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final food = _food.contains(place.tags['amenity']);
    final uri = osmElementOf(place)?.editUri ?? osmNoteUri(place);
    return Material(
      type: MaterialType.transparency,
      child: InkWell(
        borderRadius: BorderRadius.circular(12),
        onTap: () => openPlaceLink(uri),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
          decoration: BoxDecoration(
            color: cupertino ? groupedRowColor(context) : null,
            border: cupertino
                ? null
                : Border.all(color: theme.colorScheme.outlineVariant),
            borderRadius: BorderRadius.circular(12),
          ),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Icon(
                Icons.edit_location_alt_outlined,
                size: 22,
                color: theme.colorScheme.primary,
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      'Not much is mapped here yet',
                      style: theme.textTheme.bodyMedium?.copyWith(
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      '${food ? 'Know the hours, the phone number or what it serves?' : 'Know its name, when it’s open or what’s there?'}'
                      ' Add it to OpenStreetMap and every map that uses it '
                      'gets better.',
                      style: theme.textTheme.bodySmall?.copyWith(
                        color: theme.colorScheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Where the card's data came from and how fresh it is, with ways to fix it and to
/// see all of it.
///
/// "Fix something" opens the element on openstreetmap.org once it's known (see
/// [osmElementOf]), and until then a new note at the place.
class _Footer extends StatelessWidget {
  const _Footer({
    required this.place,
    required this.now,
    required this.onAllTags,
  });

  final Place place;
  final DateTime now;
  final VoidCallback onAllTags;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final cupertino = isCupertinoOf(context);
    final checked = checkMonth(place.tags['check_date']);
    final style = theme.textTheme.bodySmall?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
    final fix = osmElementOf(place)?.browseUri ?? osmNoteUri(place);
    return Container(
      key: const ValueKey('footer'),
      margin: const EdgeInsets.only(top: 18),
      padding: EdgeInsets.only(top: cupertino ? 4 : 12),
      decoration: cupertino
          ? null
          : BoxDecoration(
              border: Border(
                top: BorderSide(color: theme.colorScheme.outlineVariant),
              ),
            ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(Icons.public, size: 16, color: style?.color),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  checked == null
                      ? 'From OpenStreetMap'
                      : 'From OpenStreetMap · checked ${monthYear(checked)}',
                  style: style,
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              _FooterButton(
                icon: Icons.edit_outlined,
                label: 'Fix something',
                onPressed: () => openPlaceLink(fix),
              ),
              _FooterButton(
                icon: Icons.data_object,
                label:
                    'All ${place.tags.length} '
                    '${place.tags.length == 1 ? 'tag' : 'tags'}',
                onPressed: onAllTags,
              ),
            ],
          ),
        ],
      ),
    );
  }
}

/// A small button of the footer: outlined on Material, a grey fill on iOS.
class _FooterButton extends StatelessWidget {
  const _FooterButton({
    required this.icon,
    required this.label,
    required this.onPressed,
  });

  final IconData icon;
  final String label;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    if (!isCupertinoOf(context)) {
      return OutlinedButton.icon(
        style: const ButtonStyle(visualDensity: VisualDensity.compact),
        onPressed: onPressed,
        icon: Icon(icon, size: 16),
        label: Text(label),
      );
    }
    return AppButton(
      kind: AppButtonKind.tinted,
      icon: icon,
      label: label,
      onPressed: onPressed,
    );
  }
}

/// In the footer's place while the rest of what's known is on its way.
class _Pending extends StatelessWidget {
  const _Pending();

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final muted = theme.colorScheme.onSurfaceVariant;
    // Still, not spinning: the sheet waits on nothing but the geocoder.
    return Padding(
      padding: const EdgeInsets.only(top: 16),
      child: Row(
        children: [
          Icon(Icons.hourglass_empty, size: 16, color: muted),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              'More details are on their way',
              style: theme.textTheme.bodySmall?.copyWith(color: muted),
            ),
          ),
        ],
      ),
    );
  }
}
