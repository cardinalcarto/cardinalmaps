import 'dart:math' as math;

import 'package:flutter/services.dart' show MethodChannel;
import 'package:material_ui/material_ui.dart';

import '../routes.dart' show tabSheetMinimum;
import '../sheet/sheet.dart';
import '../ui/adaptive.dart';
import '../ui/glass.dart';
import 'compass.dart';
import 'layers.dart';
import 'location.dart';
import 'map_control.dart';

const _fab = 56.0;
const _gap = 16.0;

double _tabMinimum(SheetView sheet) {
  if (sheet.geometry.placement == SheetPlacement.docked ||
      sheet.geometry.keyboard > 0) {
    return 0;
  }
  for (final anchor in sheet.controller.anchors) {
    if (anchor.anchor == tabSheetMinimum) return anchor.extent;
  }
  return 0;
}

/// The controls usually fade from 45% to 55%. A short window may already
/// need that much space for the tab header. Leave its controls available
/// until the sheet rises further or there is no room for even one button.
double mapControlsOpacity(SheetView sheet) {
  if (sheet.geometry.placement == SheetPlacement.docked) return 1;
  final height = sheet.geometry.size.height;
  if (height <= 0) return 0;
  final start = math.max(height * 0.45, _tabMinimum(sheet));
  final last = height - sheet.geometry.padding.top - _fab - _gap;
  final end = math.min(start + height * 0.1, last);
  // Leave a short fade even if the header already fills the window.
  final band = math.max(_gap, end - start);
  return ((end - sheet.extent) / band).clamp(0.0, 1.0);
}

/// Fit the compass, layers and location side by side on a short tab.
/// Use the resting height so dragging doesn't rearrange the controls.
bool _horizontal(SheetView sheet) {
  final minimum = _tabMinimum(sheet);
  final geometry = sheet.geometry;
  return minimum > 0 &&
      // Reserve space on the other side for Settings and the credit.
      geometry.contentWidth >= 3 * _fab + 5 * _gap + MapControl.size &&
      geometry.size.height - minimum - geometry.padding.top <
          3 * _fab + 4 * _gap;
}

/// How much room to reserve beside the attribution.
double mapButtonsWidth(SheetView sheet, {required bool cupertino}) {
  final size = cupertino ? MapControl.size : _fab;
  return _horizontal(sheet) ? 3 * size + 2 * _gap : size;
}

/// [child] at [mapControlsOpacity] for [sheet], and out of reach of touches once it's
/// faded out: how every control over the map fades.
class FadesWithSheet extends StatelessWidget {
  const FadesWithSheet({super.key, required this.sheet, required this.child});

  final SheetView sheet;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final opacity = mapControlsOpacity(sheet);
    return IgnorePointer(
      ignoring: opacity == 0,
      child: Opacity(opacity: opacity, child: child),
    );
  }
}

/// The map controls follow the top of the sheet at the end of the screen.
class MapButtons extends StatefulWidget {
  const MapButtons({super.key, this.location = const MyLocationButton()});

  /// The my location button; tests give one with a fake location source.
  final Widget location;

  @override
  State<MapButtons> createState() => _MapButtonsState();
}

class _MapButtonsState extends State<MapButtons> {
  static const _display = MethodChannel('cardinal/display');
  (Size, EdgeInsets)? _window;
  List<Rect> _occlusions = const [];

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final window = (
      MediaQuery.sizeOf(context),
      MediaQuery.viewPaddingOf(context),
    );
    if (window == _window) return;
    _window = window;
    _occlusions = const [];
    if (Theme.of(context).platform == TargetPlatform.iOS &&
        window.$2.right > 0) {
      _readOcclusions(window);
    }
  }

  Future<void> _readOcclusions((Size, EdgeInsets) window) async {
    final frames = await _display.invokeListMethod<List<Object?>>('occlusions');
    if (!mounted || window != _window || frames == null) return;
    setState(() {
      _occlusions = [
        for (final frame in frames)
          Rect.fromLTRB(
            frame[0] as double,
            frame[1] as double,
            frame[2] as double,
            frame[3] as double,
          ),
      ];
    });
  }

  @override
  Widget build(BuildContext context) {
    final padding = MediaQuery.paddingOf(context);
    final cupertino = isCupertinoOf(context);
    Widget controls(Axis axis) => Flex(
      direction: axis,
      mainAxisSize: MainAxisSize.min,
      children: [
        const CompassButton(),
        SizedBox(height: cupertino ? 12 : 16, width: cupertino ? 12 : 16),
        _buttons(cupertino, axis),
      ],
    );
    final row = controls(Axis.horizontal);
    final column = controls(Axis.vertical);
    return SheetBuilder(
      builder: (context, sheet, child) {
        final docked = sheet.geometry.placement == SheetPlacement.docked;
        final bottom = 16 + (docked ? padding.bottom : sheet.obscured.bottom);
        // Include the compass even when hidden, so rotating the map never
        // moves the buttons sideways. Allow for the divider and spacing.
        final size = sheet.geometry.size;
        final bounds = Rect.fromLTWH(
          size.width - 16 - MapControl.size,
          size.height - bottom - (3 * MapControl.size + 12 + 16),
          MapControl.size,
          3 * MapControl.size + 12 + 16,
        );
        // With a bottom sheet the whole stack follows its content margin.
        // Only a docked sheet leaves the opposite edge free for controls.
        final clear =
            docked &&
            _occlusions.isNotEmpty &&
            !_occlusions.any(bounds.overlaps);
        return Stack(
          children: [
            PositionedDirectional(
              end: 16 + (clear ? 0 : padding.right),
              // Over the sheet, or the bottom bar while the sheet's below it.
              bottom: bottom,
              child: FadesWithSheet(
                sheet: sheet,
                child: _horizontal(sheet) ? row : column,
              ),
            ),
          ],
        );
      },
    );
  }

  /// The layer and my location buttons: on iOS one glass capsule, the way it groups a
  /// map's controls.
  Widget _buttons(bool cupertino, Axis axis) => cupertino
      ? AppGlassLayer(
          // More tinted than the rest: the map behind it can be anything.
          tintAmount: 0.8,
          child: GlassSurface(
            radius: MapControl.size / 2,
            floating: true,
            child: SizedBox(
              width: axis == Axis.vertical ? MapControl.size : null,
              height: axis == Axis.horizontal ? MapControl.size : null,
              child: Flex(
                direction: axis,
                mainAxisSize: MainAxisSize.min,
                children: [
                  const LayerButton(),
                  if (axis == Axis.horizontal)
                    const VerticalDivider(indent: 10, endIndent: 10)
                  else
                    const Divider(indent: 10, endIndent: 10),
                  widget.location,
                ],
              ),
            ),
          ),
        )
      : Flex(
          direction: axis,
          mainAxisSize: MainAxisSize.min,
          children: [
            const LayerButton(),
            const SizedBox(height: _gap, width: _gap),
            widget.location,
          ],
        );
}
