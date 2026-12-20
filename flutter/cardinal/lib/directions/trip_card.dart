/// The two ends of a trip at the top of the directions sheet, with the buttons that
/// leave directions and swap the ends.
library;

import 'dart:math' as math;

import 'package:cupertino_ui/cupertino_ui.dart'
    show CupertinoListSection, CupertinoListTile;
import 'package:material_ui/material_ui.dart';

import '../ui/adaptive.dart';
import '../ui/symbols.dart';
import 'directions.dart';
import 'option_row.dart' show textLinesHeight;

/// From and To as two rows of one card, each tapped to choose that end, and beside the
/// card, outside it, the button that closes directions over the one that swaps the
/// ends.
///
/// A filled card on Android, a grouped inset one on iOS, tinted rather than opaque. A
/// row is at least 44 tall
/// and grows with the system's text; a place's name stays on one line.
class TripCard extends StatelessWidget {
  const TripCard({
    super.key,
    required this.from,
    required this.to,
    required this.onEdit,
    required this.onClose,
    required this.onSwap,
  });

  final RouteEndpoint? from;
  final RouteEndpoint? to;
  final void Function(RouteField field) onEdit;
  final VoidCallback onClose;

  /// Null while there aren't two ends to swap.
  final VoidCallback? onSwap;

  static const _swap = 'Swap start and destination';

  /// The least a row is tall, and the side of each button beside the card.
  static const _minRow = 44.0;

  /// Above and below a row's text on Android, and the line between the rows.
  static const _rowPadding = 8.0, _divider = 1.0;

  /// Above and below iOS's grouped rows: the margins
  /// [CupertinoListSection.insetGrouped] puts round them.
  static const _sectionTop = 20.0, _sectionBottom = 10.0;

  /// How tall the card is at [context]'s text size, whatever its ends say: each row's
  /// one line, or the buttons beside it if they're taller. On iOS a row is a
  /// [CupertinoListTile], which is at least 44 tall too, with nothing above or below its
  /// line, and the line between the rows is a hairline.
  static double heightOf(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    final text = Theme.of(context).textTheme;
    final line = math.max(
      textLinesHeight(context, text.bodySmall!),
      textLinesHeight(context, text.bodyLarge!),
    );
    const buttons = 2 * _minRow;
    if (cupertino) {
      final row = math.max(_minRow, line);
      final divider = 1 / MediaQuery.devicePixelRatioOf(context);
      return _sectionTop + 2 * row + divider + _sectionBottom;
    }
    final row = math.max(_minRow, 2 * _rowPadding + line);
    return math.max(2 * row + _divider, buttons);
  }

  @override
  Widget build(BuildContext context) {
    final cupertino = isCupertinoOf(context);
    final theme = Theme.of(context);
    // Keep the two endpoints aligned as the From label scales up.
    final labelWidth = cupertino
        ? MediaQuery.textScalerOf(context).scale(36)
        : 34.0;
    Widget end(RouteField field) {
      final label = field == RouteField.from ? 'From' : 'To';
      final endpoint = field == RouteField.from ? from : to;
      final content = Row(
        children: [
          ConstrainedBox(
            constraints: BoxConstraints(minWidth: labelWidth),
            child: Text(
              label,
              maxLines: 1,
              style: theme.textTheme.bodySmall?.copyWith(
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              endpoint?.label ?? '',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: theme.textTheme.bodyLarge,
            ),
          ),
        ],
      );
      if (cupertino) {
        return AppListTile(title: content, onTap: () => onEdit(field));
      }
      return InkWell(
        onTap: () => onEdit(field),
        child: ConstrainedBox(
          constraints: const BoxConstraints(minHeight: _minRow),
          child: Padding(
            padding: const EdgeInsets.symmetric(
              horizontal: 12,
              vertical: _rowPadding,
            ),
            child: content,
          ),
        ),
      );
    }

    Widget action(Widget child) {
      final button = SizedBox.square(dimension: _minRow, child: child);
      return cupertino ? Expanded(child: Center(child: button)) : button;
    }

    final ends = [end(RouteField.from), end(RouteField.to)];
    return Padding(
      padding: EdgeInsets.only(
        left: cupertino ? 0 : 12,
        right: cupertino ? 6 : 4,
      ),
      child: IntrinsicHeight(
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Expanded(
              child: cupertino
                  // A tint, as the sheet is glass while it's low.
                  ? AppListSection(
                      color: groupedRowTint(context),
                      children: ends,
                    )
                  : Card.filled(
                      margin: EdgeInsets.zero,
                      clipBehavior: Clip.antiAlias,
                      shape: RoundedRectangleBorder(
                        borderRadius: BorderRadius.circular(14),
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          ends.first,
                          const Divider(height: _divider, indent: 56),
                          ends.last,
                        ],
                      ),
                    ),
            ),
            Padding(
              // Center each action on its row, including at larger text sizes.
              padding: cupertino
                  ? const EdgeInsets.only(
                      top: _sectionTop,
                      bottom: _sectionBottom,
                    )
                  : EdgeInsets.zero,
              child: Column(
                mainAxisAlignment: MainAxisAlignment.spaceBetween,
                children: [
                  action(AppCloseButton(onPressed: onClose)),
                  action(
                    AppRoundButton(
                      label: _swap,
                      icon: AppSymbols.of(context).swap,
                      onPressed: onSwap,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}
