# cardinal

A new Flutter project.

## Development defines

Servers come from `--dart-define`s, as in `dart_defines.example.json`; `lib/config.dart`
says what each one does. For development there are also:

- `CARDINAL_CANARY_RELEASES=true` selects `canary.json` under the usual
  `CARDINAL_RELEASES_URL`. The default is `latest.json`. See the
  [canary update procedure](../../publish/README.md#testing-an-update-on-canary-devices)
  for staging an update and testing existing downloads.
- `CARDINAL_SIMULATE_NAVIGATION=true`: navigation drives a simulated trip along the
  route, at a typical speed for the mode, instead of following the device's location, so
  it can be tried on the Linux desktop or at a desk. Off by default. It's honored in any
  build mode, since the desktop is run as a profile build.

On Linux, `flutter_tts` has no speech engine, so navigation's announcements are logged
as `cardinal-speech: <text>` instead of spoken.

## Navigation screenshots

`tool/navigation_screenshots.sh OUT_DIR --bucket BUCKET_DIR` takes screenshots of the
navigation screen in a simulated drive through downtown Seattle, for reviewing how it
looks: the maneuver banner with and without a secondary row, landscape, a roundabout if
the drive has one, the recenter button, and the dark theme. It needs the Seattle region
downloaded in the desktop app; `BUCKET_DIR` is a `cardinal-publish --target dir:`
release bucket, served locally as the app's release URL. `--shots progress`, `buttons`,
`steps`, `status` or `guidance` takes another set instead: trip progress, the road name
and map buttons, the banner's list of steps, the status cards, the GPS-lost indicator
and the arrival, made by steering the simulated trip from the Dart file, or lane
guidance, exit badges and the speed-limit sign on I-5 and in Wallingford.

It builds a profile build for the Linux desktop and runs
`tool/screenshots/navigation_screenshots.dart` in it with `flutter drive -d linux`, and
refuses to run anywhere else: don't run that file with `flutter test` or on a phone.
Nothing is tapped or typed: the app's own code opens the screens, starts the trip and
moves the map. The screenshots are taken in the app, not of the desktop, in a 412 × 915
view at a device pixel ratio of 2. The one place it adds to the app's store is deleted
by its ID at the end.

## Third-party notices

See `NOTICE.md`, including the maneuver icons built into `assets/fonts/CardinalIcons.ttf`
by `tool/icon_font.py`.

## Release builds with Fastlane

From `flutter/cardinal`, with Flutter 3.47.9, stable Rust, Ruby 3.3 and Bundler
installed, run `bundle install`. Android also needs the Android SDK and JDK 17;
iOS releases use Xcode 27.2 in CI. For local releases, build with the
[iOS 27.1 SDK or later](https://developer.apple.com/iphone-duo/prepare/)
so the map fills both iPhone Duo displays. Pass your real backend configuration in
`dart_defines.json` (see `dart_defines.example.json`), or use `defines:/path/to/file.json`.

```sh
bundle exec fastlane android release   # Play Store AAB (play flavor)
bundle exec fastlane android apk       # directly installable APK (sideload flavor)
bundle exec fastlane ios release       # App Store IPA, on macOS
```

The Play bundle includes ARM64 and x86-64. Play delivers the matching libraries
to each device. The sideload APK is ARM64-only (`arm64-v8a`). Both Android
release builds use Rust ThinLTO to remove unused code across crates.

Android uses the existing `android/key.properties` and release keystore. Alternatively,
set `ANDROID_KEYSTORE_PATH`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` and
`ANDROID_STORE_PASSWORD` in your environment. For local iOS builds, configure the
Runner target's signing team and distribution signing in Xcode; you can also pass
`export_options:/absolute/path/to/ExportOptions.plist` to the iOS lane.

The iOS lane disables the download plugin’s photo library access. For a direct
Flutter build or Xcode archive, export both variables before running Flutter
or launching Xcode from the same shell.

```sh
export BYPASS_PERMISSION_IOSADDTOPHOTOLIBRARY=1
export BYPASS_PERMISSION_IOSCHANGEPHOTOLIBRARY=1
```

If SwiftPM has already resolved the plugin without these settings, reset
package caches in Xcode (File → Packages → Reset Package Caches) before rebuilding.

The version and build number come from `pubspec.yaml` (for example, `0.2.0+2`).
All lanes accept `build_name:0.2.0` and `build_number:3` overrides without editing
that file. Increment the build number before producing a new store submission.

Output locations (relative to this directory):

- AAB: `build/app/outputs/bundle/playRelease/`
- APK: `build/app/outputs/flutter-apk/app-sideload-release.apk`
- IPA: `build/ios/ipa/`

### Cardinal Beta on iOS

Use the shared `beta` scheme to keep a test install alongside Cardinal. From
`flutter/cardinal` on a Mac, with the two permission flags above exported, run

```sh
flutter run --flavor beta --release --dart-define-from-file=dart_defines.json
```

Select your iPhone when prompted. For this direct install, Xcode needs development
signing for both Beta targets. The navy icon and **Cardinal Beta** label identify
the separate install. It starts with its own settings, saved places and downloads.
Both builds use the backend configured in the defines file.

Beta ignores the production RevenueCat key and has no Premium store yet. It
leaves universal links, CarPlay, Maps directions and default navigation to
stable. The Beta Live Activity returns to Beta via `cardinal-beta:///go`.
Keep shared privacy descriptions and background modes in sync between
`ios/Runner/Info.plist` and `ios/Runner/Info-beta.plist`.

For TestFlight, create a separate App Store Connect app for
`com.cardinalcarto.cardinal.beta`. The embedded extension is
`com.cardinalcarto.cardinal.beta.GoActivity`. To build
locally, run `bundle exec fastlane ios release flavor:beta`. Fastlane checks
the exported app and extension identifiers and URL schemes. Upload the
verified IPA to the Beta app with Transporter. The default Runner scheme
and all release tags (including tags containing `beta`) still use stable IDs.

### GitHub Actions

The **App release builds** workflow runs for tags matching `v*` or `app-v*`, or manually
from the Actions tab. Manual runs let you select Android, iOS, or both and optionally
override the build number. Each platform uploads its signed binary to the workflow
run's Artifacts section. Tagged builds also publish the signed APK to GitHub
Releases, independently of whether the iOS build succeeds. Manual builds only
produce workflow artifacts. Nothing is automatically uploaded to the app stores.

Release tags such as `v0.3.0-alpha.1`, `v0.3.0-beta.1` and `v0.3.0-rc.1`
(or the equivalent `app-v` tags) create GitHub **prereleases**, never marked
as Latest. Plain `v0.3.0` tags create regular releases. Obtainium skips
prereleases when its Include prereleases option is disabled, while users who
opt in can install alpha/beta APKs. Increment the Android build number for each
release, including alpha and beta builds, so updates remain installable.

Configure the following repository Actions secrets (Settings → Secrets and
variables → Actions). Only the secrets for the selected platforms are required.

| Secret | Value |
| --- | --- |
| `CARDINAL_DART_DEFINES` | Contents of the production `dart_defines.json` |
| `ANDROID_KEYSTORE_BASE64` | Base64-encoded existing Android release/upload keystore |
| `ANDROID_KEY_ALIAS` | Key alias from `key.properties` |
| `ANDROID_KEY_PASSWORD` | Key password |
| `ANDROID_STORE_PASSWORD` | Keystore password |
| `APPLE_TEAM_ID` | Apple Developer team ID |
| `MATCH_GIT_URL` | HTTPS URL of the private Fastlane Match signing repository |
| `MATCH_PASSWORD` | Match repository encryption password |
| `MATCH_GIT_BASIC_AUTHORIZATION` | Base64 of `username:token` with read access to the Match repository |

For Android, encode the existing keystore, not a new one (to preserve compatibility
with existing releases). For example, `base64 < /path/to/upload.jks` produces the
value for `ANDROID_KEYSTORE_BASE64`.

For iOS, initialize a private signing repository with [Fastlane Match](https://docs.fastlane.tools/actions/match/)
from an Apple-authenticated Mac. Import existing signing assets with `match import`
or create them with `match appstore` if needed, for both app identifiers,
`com.cardinalcarto.cardinal` and its widget extension `com.cardinalcarto.cardinal.GoActivity`,
with the correct Apple team. The workflow uses Match in
read-only mode and does not create or revoke certificates. It builds with temporary
manual signing settings and restores the Xcode project afterward.

Once secrets are set up, test with a manual workflow run. To trigger subsequent
builds from tags, update `pubspec.yaml`, commit it and tag that commit, for example:

```sh
git tag v0.3.0-beta.1
git push origin v0.3.0-beta.1
```

The tag triggers the build; `pubspec.yaml`, not the tag, supplies its version.
