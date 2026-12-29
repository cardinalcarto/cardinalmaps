/// Starting go mode from Go, and opening its screen.
library;

import 'dart:async';

import 'package:go_router/go_router.dart';
import 'package:material_ui/material_ui.dart';
import 'package:routing/routing.dart' show NavLocation;

import '../directions/connections.dart';
import '../directions/guidance_location.dart';
import '../directions/transit_plan.dart';
import '../map/map_cover.dart';
import '../routes.dart';
import '../store/store.dart' show LngLat;
import 'go_controller.dart';
import 'go_prompts.dart';
import 'go_scope.dart';

/// Go on [chain]'s journey, to [destination], getting to and from stops by [access]:
/// starts go mode for it and opens go mode's screen in place of directions
/// ([openGo]): go mode's trip has nothing more to do with the directions it was
/// chosen in. From the boarding dialog,
/// [boarded] is the ride the rider is on, on the departure [chain] takes, boarded at
/// [boardedAt], and [at] where they are ([GoController.start]).
///
/// | Go mode | Then |
/// |---|---|
/// | idle | started on the journey, its screen opened |
/// | following this journey | its screen opened, the trip as it is |
/// | following another | asked "End your current trip and start this one?": if so, that one ended and this one started, its screen opened; if not, nothing |
///
/// Completes with whether the screen was opened.
Future<bool> startGo(
  BuildContext context, {
  required ConnectionChain chain,
  required LngLat destination,
  required TransitAccess access,
  required String startName,
  required String destinationName,
  int? boarded,
  DateTime? boardedAt,
  NavLocation? at,
}) async {
  final go = GoScope.of(context).controller;
  if (go.state == GoState.idle || !go.follows(chain.journey)) {
    if (!await readyForGuidance(context) || !context.mounted) return false;
  }
  if (go.state != GoState.idle) {
    if (!go.follows(chain.journey)) {
      if (!await confirmEndTrip(context) || !context.mounted) return false;
      // Idle at once; letting go of the fixes needn't hold up the new trip.
      unawaited(go.end());
    }
  }
  if (go.state == GoState.idle) {
    go.start(
      chain,
      destination: destination,
      access: access,
      at: at,
      boarded: boarded,
      boardedAt: boardedAt,
      startName: startName,
      destinationName: destinationName,
    );
  }
  openGo(context);
  return true;
}

/// Shows go mode's screen from wherever the app is: back to the one already in the
/// stack of pages, the pages over it closed, if there is one; else pushed over the
/// page showing. What a tap on the bubble, the Android notification and the iOS Live
/// Activity all do, so none stacks a second go screen.
///
/// Turn-by-turn over go mode's screen (`/go/navigate`) goes on as it's closed: it's
/// popped, not ended.
void showGoScreen(GoRouter router) {
  final pages = [for (final p in stackedPages(router)) p.location];
  final at = pages.lastIndexOf(goLocation);
  if (at < 0) {
    unawaited(router.push(goLocation));
    return;
  }
  for (var i = pages.length - 1; i > at; i--) {
    router.pop();
  }
}

/// Opens go mode's screen in place of the directions page in the stack of pages and
/// every page over it (Trip details, say), so Back from it goes to what was under
/// directions, the destination's place; over the page showing where there's no
/// directions page. With go mode's screen in the stack already, under directions, it's
/// shown as [showGoScreen] shows it, the pages over it closed: never a second one.
void openGo(BuildContext context) {
  final router = GoRouter.of(context);
  final pages = [for (final p in stackedPages(router)) p.location];
  if (pages.contains(goLocation)) {
    showGoScreen(router);
    return;
  }
  final at = pages.lastIndexWhere(_isDirections.hasMatch);
  if (at < 0) {
    unawaited(router.push(goLocation));
    return;
  }
  for (var i = pages.length - 1; i > at; i--) {
    router.pop();
  }
  router.pushReplacement(goLocation);
}

/// A directions page's location, `/place/<id>/directions`.
final _isDirections = RegExp(r'^/place/[^/]+/directions$');

/// Takes [goLink] when the platform opens the app with it, as a tap on go mode's iOS
/// Live Activity does: go mode's screen shown as [showGoScreen] shows it, back to the
/// one in the stack or over the page showing, rather than in place of every page as
/// the router takes a deep link. Nothing while [go] is idle, as when an activity left
/// from a run that's over is tapped. Other links go on to the router.
///
/// Added to the binding before the app runs, so it hears links before the router does.
/// (The router's own `onEnter` could take the link too, but having one makes every
/// navigation wait a microtask, which moves pages a frame late.)
class GoLinkObserver with WidgetsBindingObserver {
  GoLinkObserver({required this.router, required this.go});

  final GoRouter router;
  final GoController go;

  @override
  Future<bool> didPushRouteInformation(
    RouteInformation routeInformation,
  ) async {
    final uri = routeInformation.uri;
    final link = Uri.parse(goLink);
    final path = uri.path.endsWith('/') && uri.path.length > 1
        ? uri.path.substring(0, uri.path.length - 1)
        : uri.path;
    if (uri.scheme != link.scheme || path != link.path) return false;
    if (go.state != GoState.idle) showGoScreen(router);
    return true;
  }
}
