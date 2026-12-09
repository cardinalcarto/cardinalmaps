import 'package:material_ui/material_ui.dart';
import 'package:sparkle/sparkle.dart';
import 'package:url_launcher/url_launcher.dart';

import '../l10n/app_localizations.dart';
import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import 'buttons.dart';
import 'map.dart';
import 'map_control.dart';

/// The map's credits (see [SparkleAttribution]), in the bottom start corner, riding the
/// top of the sheet across from [MapButtons] and fading as they do. Its links open in
/// the browser.
///
/// After the style's credits, it credits the Oregon Department of Transportation for
/// live traffic, as TripCheck's terms ask, whether or not the map shows any traffic.
/// Like the style's, it isn't shown while the style has no credits (as while it loads).
class MapAttribution extends StatelessWidget {
  const MapAttribution({super.key});

  @override
  Widget build(BuildContext context) {
    final padding = MediaQuery.paddingOf(context);
    final scheme = Theme.of(context).colorScheme;
    final l10n = AppLocalizations.of(context);
    // Clear of the buttons at the end: a floating action button, or iOS's capsule.
    final buttons = isCupertinoOf(context) ? MapControl.size : 56.0;
    return SheetBuilder(
      child: SparkleAttribution(
        controller: MapScope.of(context),
        credits: [AttributionSpan(l10n.mapCreditsTraffic, link: _odotTerms)],
        onLink: (link) => launchUrl(link, mode: LaunchMode.externalApplication),
        background: scheme.surfaceContainer.withValues(alpha: 0.85),
        foreground: scheme.onSurfaceVariant,
        showLabel: l10n.mapCreditsShow,
        hideLabel: l10n.mapCreditsHide,
      ),
      builder: (context, sheet, child) {
        final docked = sheet.geometry.placement == SheetPlacement.docked;
        return Stack(
          children: [
            PositionedDirectional(
              start: 16 + padding.left,
              end: 16 + buttons + 16 + padding.right,
              bottom: 16 + (docked ? padding.bottom : sheet.obscured.bottom),
              // As the buttons fade.
              child: FadesWithSheet(
                sheet: sheet,
                child: Align(
                  alignment: AlignmentDirectional.bottomStart,
                  child: child,
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// ODOT's credit and the disclaimer its terms ask to be repeated with the data, in our
/// terms' list of providers, as for the app's other upstream providers.
final _odotTerms = Uri.parse('https://cardinalcarto.com/terms.html#odot');
