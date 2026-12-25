/// Controls that are Cupertino on iOS and macOS and Material elsewhere, chosen by the
/// theme's platform (see `appTheme`), so a test can pick either.
library;

import 'package:cupertino_ui/cupertino_ui.dart'
    show
        CupertinoActivityIndicator,
        CupertinoButton,
        CupertinoButtonSize,
        CupertinoDialogAction,
        CupertinoIcons,
        CupertinoListSection,
        CupertinoListTile,
        CupertinoListTileChevron,
        CupertinoSlidingSegmentedControl,
        CupertinoSwitch;
import 'package:material_ui/material_ui.dart';

import 'glass.dart';
import 'haptics.dart';
import 'theme.dart';

/// Whether the theme's platform gets the iOS look.
bool isCupertinoOf(BuildContext context) =>
    isCupertino(Theme.of(context).platform);

/// How prominent an [AppButton] is.
enum AppButtonKind {
  /// The accent filled in: the one main action.
  filled,

  /// A wash of the accent: actions beside the main one.
  tinted,

  /// Just the label: minor actions.
  plain,
}

/// A button with a [label] and maybe an [icon] before it.
class AppButton extends StatelessWidget {
  const AppButton({
    super.key,
    required this.label,
    required this.onPressed,
    this.icon,
    this.kind = AppButtonKind.filled,
    this.busy = false,
  });

  final String label;
  final IconData? icon;
  final AppButtonKind kind;

  /// Null disables the button.
  final VoidCallback? onPressed;

  /// Whether a spinner shows in place of the label, which keeps its room so the button
  /// stays the same size.
  final bool busy;

  /// [label], or a spinner over its room while [busy].
  Widget _label(BuildContext context, Widget label) {
    if (!busy) return label;
    return Stack(
      alignment: Alignment.center,
      children: [
        Visibility(
          visible: false,
          maintainSize: true,
          maintainAnimation: true,
          maintainState: true,
          child: label,
        ),
        isCupertinoOf(context)
            ? const CupertinoActivityIndicator()
            : const SizedBox.square(
                dimension: 18,
                child: CircularProgressIndicator(strokeWidth: 2),
              ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    if (isCupertinoOf(context)) {
      final child = icon == null
          ? _label(context, Text(label))
          : Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(icon, size: 20),
                const SizedBox(width: 6),
                Flexible(child: Text(label, overflow: TextOverflow.ellipsis)),
              ],
            );
      return switch (kind) {
        AppButtonKind.filled => CupertinoButton.filled(
          sizeStyle: CupertinoButtonSize.medium,
          onPressed: onPressed,
          child: child,
        ),
        AppButtonKind.tinted => CupertinoButton.tinted(
          sizeStyle: CupertinoButtonSize.medium,
          onPressed: onPressed,
          child: child,
        ),
        AppButtonKind.plain => CupertinoButton(
          sizeStyle: CupertinoButtonSize.medium,
          onPressed: onPressed,
          child: child,
        ),
      };
    }
    final text = _label(context, Text(label));
    final glyph = icon == null ? null : Icon(icon);
    return switch (kind) {
      AppButtonKind.filled =>
        glyph == null
            ? FilledButton(onPressed: onPressed, child: text)
            : FilledButton.icon(onPressed: onPressed, icon: glyph, label: text),
      AppButtonKind.tinted =>
        glyph == null
            ? FilledButton.tonal(onPressed: onPressed, child: text)
            : FilledButton.tonalIcon(
                onPressed: onPressed,
                icon: glyph,
                label: text,
              ),
      AppButtonKind.plain =>
        glyph == null
            ? TextButton(onPressed: onPressed, child: text)
            : TextButton.icon(onPressed: onPressed, icon: glyph, label: text),
    };
  }
}

/// Rows grouped together: an inset grouped list on iOS, a card of rows elsewhere.
class AppListSection extends StatelessWidget {
  const AppListSection({
    super.key,
    required this.children,
    this.header,
    this.footer,
    this.color,
  });

  /// Usually [AppListTile]s.
  final List<Widget> children;
  final String? header;
  final String? footer;

  /// The rows' fill on iOS, if not [groupedRowColor].
  final Color? color;

  @override
  Widget build(BuildContext context) {
    if (isCupertinoOf(context)) {
      return CupertinoListSection.insetGrouped(
        // The sheet is the background.
        backgroundColor: const Color(0x00000000),
        decoration: BoxDecoration(
          color: color ?? groupedRowColor(context),
          borderRadius: BorderRadius.circular(10),
        ),
        // The margin above is for a header; without one, just a little room.
        topMargin: header == null ? 8 : null,
        header: header == null
            ? null
            : Semantics(
                header: true,
                child: Text(
                  header!,
                  style: Theme.of(context).textTheme.titleMedium,
                ),
              ),
        footer: footer == null
            ? null
            : Text(footer!, style: _sectionNote(context)),
        children: children,
      );
    }
    final theme = Theme.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (header case final header?)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
              child: Text(header, style: theme.textTheme.titleSmall),
            ),
          Card.filled(
            // Each row needs its own accessibility bounds as a tall card scrolls.
            semanticContainer: false,
            margin: EdgeInsets.zero,
            clipBehavior: Clip.antiAlias,
            child: Column(
              children: [
                for (final (i, child) in children.indexed) ...[
                  if (i > 0) const Divider(height: 1, indent: 16),
                  child,
                ],
              ],
            ),
          ),
          if (footer case final footer?)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
              child: Text(
                footer,
                style: theme.textTheme.bodySmall?.copyWith(
                  color: theme.colorScheme.onSurfaceVariant,
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// The color of grouped rows on a sheet: white over the light sheet, and a step
/// lighter than the dark one, as iOS raises rows on an elevated sheet.
Color groupedRowColor(BuildContext context) {
  final colors = Theme.of(context).colorScheme;
  return Theme.of(context).brightness == Brightness.dark
      ? colors.surfaceContainerHigh
      : colors.surface;
}

/// [groupedRowColor] as a tint, for rows on the sheet while it's glass, as it is on
/// iOS while it's low: nothing on glass is opaque.
Color groupedRowTint(BuildContext context) =>
    groupedRowColor(context).withValues(alpha: 0.7);

/// The style of an [AppListSection]'s footer on iOS: Footnote, secondary.
TextStyle? _sectionNote(BuildContext context) {
  final theme = Theme.of(context);
  return theme.textTheme.bodySmall?.copyWith(
    color: theme.colorScheme.onSurfaceVariant,
  );
}

/// A row of an [AppListSection].
class AppListTile extends StatelessWidget {
  const AppListTile({
    super.key,
    required this.title,
    this.subtitle,
    this.leading,
    this.trailing,
    this.onTap,
    this.chevron = false,
    this.padding,
  });

  final Widget title;
  final Widget? subtitle;
  final Widget? leading;

  /// Shown at the end, instead of the chevron.
  final Widget? trailing;
  final VoidCallback? onTap;

  /// Whether a chevron at the end says the row opens something.
  final bool chevron;

  /// Around the row's content, if not the platform's own.
  final EdgeInsetsGeometry? padding;

  @override
  Widget build(BuildContext context) {
    if (isCupertinoOf(context)) {
      return CupertinoListTile(
        title: title,
        subtitle: subtitle,
        leading: leading,
        trailing:
            trailing ?? (chevron ? const CupertinoListTileChevron() : null),
        onTap: onTap,
        padding: padding,
      );
    }
    return ListTile(
      title: title,
      subtitle: subtitle,
      leading: leading,
      trailing: trailing ?? (chevron ? const Icon(Icons.chevron_right) : null),
      onTap: onTap,
      contentPadding: padding,
    );
  }
}

/// An on/off switch: iOS's or Material's.
class AppSwitch extends StatelessWidget {
  const AppSwitch({super.key, required this.value, required this.onChanged});

  final bool value;

  /// Null disables it.
  final ValueChanged<bool>? onChanged;

  @override
  Widget build(BuildContext context) {
    if (isCupertinoOf(context)) {
      return CupertinoSwitch(value: value, onChanged: onChanged);
    }
    return Switch(value: value, onChanged: onChanged);
  }
}

/// A switch and its description, with one accessible action for the whole row.
class AppSwitchTile extends StatelessWidget {
  const AppSwitchTile({
    super.key,
    this.leading,
    required this.title,
    required this.description,
    required this.value,
    required this.onChanged,
  });

  final Widget? leading;
  final String title;
  final String description;
  final bool value;
  final ValueChanged<bool>? onChanged;

  // CupertinoListTile defaults both labels to a single ellipsized line.
  Widget _text(String label) => Builder(
    builder: (context) => DefaultTextStyle(
      style: DefaultTextStyle.of(context).style,
      child: Text(label),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final control = AppSwitch(value: value, onChanged: onChanged);
    final em = MediaQuery.textScalerOf(context).scale(16);
    final toggle = onChanged == null ? null : () => onChanged!(!value);
    // The Material list tile reports itself as enabled even with a disabled
    // switch. Expose the row as one switch with the actual state and action.
    return Semantics(
      container: true,
      excludeSemantics: true,
      label: '$title\n$description',
      toggled: value,
      enabled: onChanged != null,
      focusable: onChanged != null,
      onTap: toggle,
      child: LayoutBuilder(
        builder: (context, constraints) {
          // In a side-by-side tile the insets, switch and optional icon
          // leave the labels little room at larger text sizes.
          final controls = leading == null ? 100 : 140;
          final stacked = constraints.maxWidth < controls + 8 * em;
          return AppListTile(
            leading: stacked ? null : leading,
            padding: stacked ? const EdgeInsets.all(8) : null,
            title: !stacked
                ? _text(title)
                : Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(children: [?leading, const Spacer(), control]),
                      const SizedBox(height: 4),
                      _text(title),
                    ],
                  ),
            subtitle: _text(description),
            trailing: stacked ? null : control,
            onTap: toggle,
          );
        },
      ),
    );
  }
}

/// A choice of one of [segments], keyed by their values.
class AppSegmentedControl<T extends Object> extends StatelessWidget {
  const AppSegmentedControl({
    super.key,
    required this.segments,
    required this.selected,
    required this.onChanged,
  }) : assert(segments.length >= 2);

  final Map<T, Widget> segments;
  final T selected;
  final ValueChanged<T> onChanged;

  void _change(T value) {
    if (value == selected) return;
    Haptics.selection();
    onChanged(value);
  }

  @override
  Widget build(BuildContext context) {
    if (isCupertinoOf(context)) {
      return CupertinoSlidingSegmentedControl<T>(
        groupValue: selected,
        children: segments,
        onValueChanged: (value) {
          if (value != null) _change(value);
        },
      );
    }
    return SegmentedButton<T>(
      showSelectedIcon: false,
      segments: [
        for (final MapEntry(key: value, value: label) in segments.entries)
          ButtonSegment(value: value, label: label),
      ],
      selected: {selected},
      onSelectionChanged: (values) => _change(values.single),
    );
  }
}

/// A button of an [showAppDialog], which closes the dialog with [value].
class AppDialogAction<T> {
  const AppDialogAction({
    required this.label,
    required this.value,
    this.isDefault = false,
    this.isDestructive = false,
  });

  final String label;
  final T value;

  /// The action Return takes, in bold on iOS.
  final bool isDefault;

  /// An action that deletes or can't be undone, in red.
  final bool isDestructive;
}

/// Shows an alert: Cupertino's on iOS, Material's elsewhere. Completes with the value
/// of the action tapped, or null if it was dismissed.
/// Set [scrollable] for long messages on Material. Cupertino already scrolls.
Future<T?> showAppDialog<T>({
  required BuildContext context,
  required String title,
  String? message,
  Widget? content,
  bool scrollable = false,
  required List<AppDialogAction<T>> actions,
}) {
  assert(message == null || content == null);
  return showAdaptiveDialog<T>(
    context: context,
    builder: (context) {
      final cupertino = isCupertinoOf(context);
      final error = Theme.of(context).colorScheme.error;
      return AlertDialog.adaptive(
        title: Text(title),
        content: content ?? (message == null ? null : Text(message)),
        scrollable: scrollable,
        actions: [
          for (final action in actions)
            if (cupertino)
              CupertinoDialogAction(
                isDefaultAction: action.isDefault,
                isDestructiveAction: action.isDestructive,
                onPressed: () => Navigator.pop(context, action.value),
                child: Text(action.label),
              )
            else
              TextButton(
                onPressed: () => Navigator.pop(context, action.value),
                child: Text(
                  action.label,
                  style: action.isDestructive ? TextStyle(color: error) : null,
                ),
              ),
        ],
      );
    },
  );
}

/// An icon action on a sheet. Only controls floating over scrolling content
/// need their own glass. Inline actions share the sheet's material.
class AppRoundButton extends StatelessWidget {
  const AppRoundButton({
    super.key,
    required this.label,
    required this.icon,
    required this.onPressed,
    this.floating = false,
  });

  final String label;
  final IconData icon;
  final VoidCallback? onPressed;
  final bool floating;

  @override
  Widget build(BuildContext context) {
    if (!isCupertinoOf(context)) {
      return IconButton(tooltip: label, icon: Icon(icon), onPressed: onPressed);
    }
    final colors = Theme.of(context).colorScheme;
    const diameter = 34.0;
    final glyph = SizedBox.square(
      dimension: diameter,
      child: Icon(
        icon,
        size: 18,
        color: onPressed == null
            ? Theme.of(context).disabledColor
            : colors.onSurface,
      ),
    );
    return Semantics(
      // CupertinoButton can still expose a tap when disabled. Mirror the
      // actual callback so an unavailable Swap has no VoiceOver action.
      button: true,
      enabled: onPressed != null,
      excludeSemantics: true,
      onTap: onPressed,
      label: label,
      child: CupertinoButton(
        padding: EdgeInsets.zero,
        minimumSize: const Size.square(44),
        onPressed: onPressed,
        child: floating
            ? GlassSurface(radius: diameter / 2, floating: true, child: glyph)
            : DecoratedBox(
                decoration: BoxDecoration(
                  color: colors.onSurface.withValues(alpha: 0.08),
                  shape: BoxShape.circle,
                ),
                child: glyph,
              ),
      ),
    );
  }
}

/// Closes a sheet or page.
class AppCloseButton extends StatelessWidget {
  const AppCloseButton({
    super.key,
    required this.onPressed,
    this.floating = false,
  });

  final VoidCallback onPressed;
  final bool floating;

  @override
  Widget build(BuildContext context) => AppRoundButton(
    label: 'Close',
    icon: isCupertinoOf(context) ? CupertinoIcons.xmark : Icons.close,
    onPressed: onPressed,
    floating: floating,
  );
}

/// One of a row of actions, as a place card has: on iOS a rounded button with its
/// [icon] over its [label], made to share a row equally; elsewhere a button with the
/// icon before the label, as tall as the directions sheet's (`TripButtons`), filled in
/// the accent if [kind] is filled and in the secondary container's tone otherwise.
class AppActionButton extends StatelessWidget {
  const AppActionButton({
    super.key,
    required this.icon,
    required this.label,
    required this.onPressed,
    this.kind = AppButtonKind.tinted,
    this.roomFor = const [],
  });

  final IconData icon;
  final String label;
  final VoidCallback? onPressed;
  final AppButtonKind kind;

  /// Other labels the button may change to (Save's Manage), which it keeps room for
  /// where it takes its own width, so that changing doesn't move what's beside it.
  final List<String> roomFor;

  @override
  Widget build(BuildContext context) {
    if (!isCupertinoOf(context)) {
      final style = FilledButton.styleFrom(minimumSize: const Size(0, 48));
      final text = roomFor.isEmpty
          ? Text(label)
          : Builder(
              builder: (context) {
                final style = DefaultTextStyle.of(context).style;
                final scaler = MediaQuery.textScalerOf(context);
                var widest = 0.0;
                for (final other in roomFor) {
                  final painter = TextPainter(
                    text: TextSpan(text: other, style: style),
                    textDirection: Directionality.of(context),
                    textScaler: scaler,
                    maxLines: 1,
                  )..layout();
                  if (painter.width > widest) widest = painter.width;
                  painter.dispose();
                }
                return ConstrainedBox(
                  constraints: BoxConstraints(minWidth: widest.ceilToDouble()),
                  child: Text(label, textAlign: TextAlign.center),
                );
              },
            );
      return kind == AppButtonKind.filled
          ? FilledButton.icon(
              onPressed: onPressed,
              style: style,
              icon: Icon(icon),
              label: text,
            )
          : FilledButton.tonalIcon(
              onPressed: onPressed,
              style: style,
              icon: Icon(icon),
              label: text,
            );
    }
    final theme = Theme.of(context);
    final filled = kind == AppButtonKind.filled;
    final color = filled
        ? theme.colorScheme.onPrimary
        : theme.colorScheme.primary;
    final child = Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(icon, size: 22, color: color),
        const SizedBox(height: 2),
        Text(
          label,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: theme.textTheme.labelMedium?.copyWith(
            color: color,
            fontWeight: FontWeight.w600,
          ),
        ),
      ],
    );
    const padding = EdgeInsets.symmetric(vertical: 8, horizontal: 4);
    final radius = BorderRadius.circular(14);
    return Semantics(
      button: true,
      label: label,
      enabled: onPressed != null,
      excludeSemantics: true,
      onTap: onPressed,
      child: filled
          ? CupertinoButton.filled(
              padding: padding,
              borderRadius: radius,
              minimumSize: const Size(0, 56),
              onPressed: onPressed,
              child: child,
            )
          : CupertinoButton.tinted(
              padding: padding,
              borderRadius: radius,
              minimumSize: const Size(0, 56),
              onPressed: onPressed,
              child: child,
            ),
    );
  }
}

/// The top of a sheet that asks for something: on iOS its title centered between
/// [cancel] at the start and the [done] action at the end, as iOS heads its sheets;
/// elsewhere just the title, the actions being the sheet's own buttons below.
class AppSheetBar extends StatelessWidget {
  const AppSheetBar({
    super.key,
    required this.title,
    this.cancel = 'Cancel',
    this.onCancel,
    this.done = 'Done',
    this.onDone,
  });

  final String title;
  final String cancel;

  /// Null leaves Cancel out.
  final VoidCallback? onCancel;
  final String done;

  /// Null disables [done].
  final VoidCallback? onDone;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    if (!isCupertinoOf(context)) {
      return Padding(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
        child: Text(title, style: theme.textTheme.titleMedium),
      );
    }
    return SizedBox(
      height: 44,
      child: NavigationToolbar(
        middleSpacing: 8,
        leading: onCancel == null
            ? null
            : CupertinoButton(
                padding: const EdgeInsets.symmetric(horizontal: 16),
                onPressed: onCancel,
                child: Text(cancel),
              ),
        middle: Text(
          title,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: theme.textTheme.titleMedium,
        ),
        trailing: CupertinoButton(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          onPressed: onDone,
          child: Text(
            done,
            style: const TextStyle(fontWeight: FontWeight.w600),
          ),
        ),
      ),
    );
  }
}

/// Shows a sheet of [builder]'s, above the app's own sheet: iOS's sheet on iOS, through
/// the theme, and Material's elsewhere.
Future<T?> showAppSheet<T>({
  required BuildContext context,
  required WidgetBuilder builder,
  bool useSafeArea = false,
}) => showModalBottomSheet<T>(
  context: context,
  isScrollControlled: true,
  useSafeArea: useSafeArea,
  // Above the app's sheet, whose pages must stay current.
  useRootNavigator: true,
  showDragHandle: true,
  builder: builder,
);
