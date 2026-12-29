/// On-device sessions, access policy and collaborative documents for Cardinal.
library;

import 'package:flutter/foundation.dart' show kDebugMode;
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart'
    show ExternalLibraryLoaderConfig, loadExternalLibrary;

import 'src/rust/frb_generated.dart';

export 'src/rust/api.dart' show MapActionError, NativeMaps, Outgoing;

Future<void>? _init;

Future<void> initSharedMaps() => _init ??= _initialize();

Future<void> _initialize() async {
  if (RustLib.instance.initialized) return;
  const defaults = RustLib.kDefaultExternalLibraryLoaderConfig;
  // Host tests use the Cargo workspace. A packaged app should always
  // load its own bridge regardless of the launch directory.
  final library = await loadExternalLibrary(
    ExternalLibraryLoaderConfig(
      stem: defaults.stem,
      ioDirectory: kDebugMode ? '../../crates/target/release/' : null,
      webPrefix: defaults.webPrefix,
    ),
  );
  await RustLib.init(externalLibrary: library);
}
