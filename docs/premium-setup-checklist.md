# Premium setup checklist

What has to exist outside the repo before the app's paywall works (see
`flutter/cardinal/docs/premium.md` for how the app behaves). Checked against RevenueCat's
and Google's docs on 2026-11-28; consoles move things around, so treat menu paths as
approximate.

Names the app relies on:

- Entitlement identifier: `premium` (`premiumEntitlement` in
  `flutter/cardinal/lib/premium/purchases.dart`).
- The paywall sells the **current offering's Monthly package** (`$rc_monthly`).
- App IDs: `com.cardinalcarto.cardinal` (Play flavor, iOS) and
  `com.cardinalcarto.cardinal.direct` (sideload flavor).
- Dart defines: `CARDINAL_REVENUECAT_ANDROID_KEY`, `CARDINAL_REVENUECAT_SIDELOAD_KEY`,
  `CARDINAL_REVENUECAT_IOS_KEY`, and `CARDINAL_SATELLITE_TILEJSON` for Satellite's
  imagery (section 5).

## 1. RevenueCat

- [ ] Create a project.
- [ ] Add apps:
  - [ ] **Google Play**: package `com.cardinalcarto.cardinal`, for the Play flavor.
  - [ ] **The sideload flavor's own Android app**: package
        `com.cardinalcarto.cardinal.direct`. The Android SDK needs an Android app's key,
        and the package differs from the Play app's, so it gets its own app in the same
        project (no Play listing or service credentials behind it). Its purchases come
        from Web Billing, redeemed into it, and the `premium` entitlement is shared across
        the project.
  - [ ] **App Store**: bundle ID `com.cardinalcarto.cardinal`.
  - [ ] **Web Billing** (RevenueCat Billing): connect the Stripe account. Under App
        Information, add the app name, icon and at least one store link (redemption links
        need them).
  - [ ] **Test Store**: for profile builds before the stores are ready.
- [ ] Create the entitlement `premium`.
- [ ] Add the products once they exist in each store (sections 2–4) and attach each one to
      `premium`:
  - [ ] Play: `<subscription id>:<base plan id>`.
  - [ ] App Store: the auto-renewable subscription's product ID.
  - [ ] Web Billing: a monthly product with the same trial length.
  - [ ] Test Store: a monthly product with a trial.
- [ ] Create an offering (e.g. `default`), make it **Current**, and add a **Monthly**
      package holding the Play, App Store, Web Billing and Test Store products.
- [ ] Copy the public SDK keys into the build's `dart_defines.json` (gitignored; for CI,
      the `CARDINAL_DART_DEFINES` secret):
  - [ ] `CARDINAL_REVENUECAT_ANDROID_KEY`: the Play app's `goog_…` key, or the Test Store's
        `test_…` key for Test Store builds.
  - [ ] `CARDINAL_REVENUECAT_SIDELOAD_KEY`: the Web Billing config's public key
        (`strp_…`; `strp_sb_…` for the sandbox).
  - [ ] `CARDINAL_REVENUECAT_SIDELOAD_PURCHASE_LINK`: the Web Purchase Link, with no
        customer on it (Funnels → Purchase Links → Share URL; the Sandbox URL for sandbox
        builds). Kept out of git, as the keys are.
  - [ ] `CARDINAL_REVENUECAT_SIDELOAD_SCHEME`: the redemption links' scheme (`rc-…`).
        The sideload flavor's manifest takes it from here too.
  - [ ] `CARDINAL_REVENUECAT_IOS_KEY`: the App Store app's `appl_…` key, or the Test Store's.
  - A build without its key has no store: features stay locked and the paywall says
    subscriptions aren't available.
- [ ] Web Billing config for the sideload app: its products, its own redemption setup
      (the redemption deep link has to open `com.cardinalcarto.cardinal.direct`, not the
      Play app).
- [ ] Web Billing → Redemption Links: set **Enable only for Sandbox** first. Note the
      custom scheme it shows (`rc-…`): `CARDINAL_REVENUECAT_SIDELOAD_SCHEME`. Every
      sideload purchase is anonymous and redeemed by link, so the app can't sell without
      this; enable it for production before a production build ships. Leave the emails
      that replace an expired or spent link on: they're how a new install restores.
- [ ] A Web Purchase Link (Funnels → Purchase Links) for the current offering, the one
      whose monthly package the app prices itself from.
- [ ] A Stripe Customer Portal URL in the Stripe config, or Manage subscription has
      nowhere to go (`management_url` is empty without one).

## 2. Google Play Console

- [ ] **Payments profile / merchant account**: Setup → Payments profile; link it to the
      developer account so the app can sell.
- [ ] **Subscription**: Monetize with Play → Products → Subscriptions → Create.
  - [ ] Base plan: auto-renewing, billing period 1 month, prices per country.
  - [ ] Offer on that base plan: **Free trial** phase of the chosen length, eligibility
        "New customer acquisition" (never had this subscription). The app shows the trial
        only when Play offers it to that customer.
  - [ ] Activate the base plan and the offer.
- [ ] **License testers**: Settings (All apps) → License testing: add the testers' Google
      accounts to a list and select it.
- [ ] **Service account for RevenueCat**:
  - [ ] In Google Cloud (same project as below): enable the Google Play Android Developer
        API and the Google Play Developer Reporting API.
  - [ ] Create a service account with the **Pub/Sub Editor** and **Monitoring Viewer**
        roles (Pub/Sub Admin if topic creation fails), and a JSON key for it.
  - [ ] Play Console → Users and permissions → invite the service account's email; add
        the app; grant: View app information and download bulk reports; View financial
        data, orders and cancellation survey responses; Manage orders and subscriptions;
        Manage store presence.
  - [ ] Upload the JSON in RevenueCat → Play app → Service Account Credentials JSON, then
        delete the local file. It can take up to 36 hours to start working.
- [ ] **Real-time developer notifications (RTDN)**:
  - [ ] Enable Pub/Sub in the same Google Cloud project.
  - [ ] RevenueCat → Play app settings → Connect to Google, copy the Topic ID.
  - [ ] Play Console → Monetize with Play → Monetization setup → Real-time developer
        notifications: paste the topic, content "Subscriptions, voided purchases, and all
        one-time products", save, **Send test notification**.
  - [ ] Check RevenueCat shows "Last received". If not, add
        `google-play-developer-notifications@system.gserviceaccount.com` as a Pub/Sub
        Publisher on the topic and test again.

### Testing purchases on Play

- [ ] Build the Play flavor (`flutter build appbundle --release --flavor play
      --dart-define-from-file=dart_defines.json`) and upload it to a **closed testing**
      track. It needn't be rolled out, but it must show as available there.
- [ ] Add the tester accounts to the track's list and open its opt-in URL signed in as
      each. Without this, products don't load.
- [ ] A tester who's on the track and a license tester gets the test card. Test monthly
      subscriptions renew about every 5 minutes, at most six times.
- [ ] Profile builds on the dev phone (`flutter build apk --profile --flavor play`) work
      against the Test Store key without any of the above.

## 3. App Store Connect

- [ ] Sign the Paid Apps Agreement and fill in banking and tax.
- [ ] Create a subscription group and an auto-renewable subscription, 1 month, with an
      introductory offer: free trial of the chosen length.
- [ ] Create an In-App Purchase key (Users and Access → Integrations → In-App Purchase),
      upload the `.p8`, key ID and issuer ID to RevenueCat's App Store app.
- [ ] App Store Server Notifications (V2): paste the URL RevenueCat gives into the app's
      production and sandbox fields.
- [ ] Xcode: add the **In-App Purchase** capability to the Runner target (not needed for
      the Test Store). purchases_flutter resolves through Swift Package Manager on the next
      `flutter build ios`; no Podfile change.
- [ ] App Review needs the privacy policy and terms (EULA) links in the App Store listing
      too. The paywall and Settings link https://cardinalcarto.com/privacy.html and
      https://cardinalcarto.com/terms.html; both pages must be live before review.
- [ ] Update the App Privacy answers to match section 6.

## 4. Stripe (Web Billing, for sideloaded APKs)

- [ ] **Existing APK installs must reinstall.** GitHub/Obtainium APKs are now the sideload
      flavor, `com.cardinalcarto.cardinal.direct`, a different app from the old
      `com.cardinalcarto.cardinal` APKs: they install beside them and don't update them.
      Tell testers to uninstall the old one (its saved places and offline areas don't
      carry over) and point Obtainium at the new APK.

- [ ] Stripe account connected in RevenueCat (section 1); RevenueCat creates the Stripe
      products and prices from the Web Billing products.
- [ ] Sandbox purchase from the sideload build's paywall on a phone: checkout in the
      browser, then its last page's button back into the app, which unlocks.
- [ ] Restore on a second install (or after clearing the app's data): open the link in
      the receipt email, which is spent; a new one arrives by email; opening that
      unlocks, and the first install stays unlocked.

## 5. Stadia Maps (Satellite imagery)

The app asks Stadia Maps for the imagery itself, with a key built into the app (Stadia's
setup for mobile apps; their terms forbid proxying it). See
`flutter/cardinal/docs/offline-mode.md` (Satellite) for what the app does with it.

- [ ] A Stadia Maps account on the **Standard plan or higher**: satellite imagery isn't
      in the lower plans.
- [ ] **One API key per app**, as Stadia's terms require: create a property for Cardinal
      in the client dashboard and its own key; don't reuse a key from another app or
      site. (Whether the Play, sideload and iOS builds of Cardinal count as one app is
      worth confirming with Stadia.)
- [ ] Put the TileJSON URL, key included, in the build's `dart_defines.json` (gitignored;
      for CI, the `CARDINAL_DART_DEFINES` secret):
      `"CARDINAL_SATELLITE_TILEJSON":
      "https://tiles.stadiamaps.com/data/imagery.json?api_key=<key>"`. Never commit the
      key; `dart_defines.example.json` has a placeholder. A build without it shows the
      Satellite row as "Not available in this build".
- [ ] Accept that the key can be extracted from the APK or IPA, and that Premium's gate
      on Satellite is in the app only: watch usage in Stadia's dashboard, and rotate the
      key (a new build) if it's abused.
- [ ] Check a profile build: Satellite shows imagery, and the credit line reads "©
      OpenStreetMap · © Stadia Maps © CNES, Distribution Airbus DS, …".

## 6. Data safety form (Play) and privacy policy

The privacy page in the cardinalcarto.com repo (`privacy.html`, at
https://cardinalcarto.com/privacy.html) is the source of truth; the drafts here follow it,
and where they differ, it wins.

The new data is purchase history and an app-scoped anonymous ID, through RevenueCat and
Google Play. RevenueCat processes it on our behalf and on our instructions, so under Play's
definitions it's a service provider: the data is **collected**, not **shared**. Routing
stays on the device, so no location is collected for it.

Satellite adds another: while Satellite is the map's style, the phone asks Stadia Maps
for imagery tiles directly, so Stadia receives the user's **IP address** and, from the
tiles asked for, the **area and zoom being viewed**, which is often around where the user
is. Nothing goes through us, and Stadia doesn't get an account or an ID of ours.

Draft answers (add to what the form already declares):

| Data type | Collected | Shared | Ephemeral | Required? | Purposes |
| --- | --- | --- | --- | --- | --- |
| Financial info → Purchase history | Yes | No | No | Optional (only when subscribing) | App functionality, Account management |
| Device or other IDs | Yes (RevenueCat's anonymous app user ID) | No | No | Optional (only in builds with a store) | App functionality, Account management |
| Location → Approximate location | Yes (the area viewed in Satellite, with the IP address, sent to Stadia Maps) | Yes, to be conservative (see below) | No, unless Stadia confirms it doesn't keep request logs | Optional (only while Satellite is shown) | App functionality |

- Satellite (draft, conservative; **confirm before submitting**): Play counts data sent
  from the app to a third party's server as collected, and as shared unless the third
  party is a service provider processing it only on our behalf. Stadia serves the tiles
  for us, so "Shared: No" may be right if their terms or a data processing agreement say
  they act as our processor; until that's confirmed, declare it shared. The IP address
  isn't a data type of its own, but Play treats data that can place a user to 3 km² or
  more as approximate location, and the tiles viewed (often around the user) with the
  IP can, so declare **Approximate location**, not precise. Check Stadia's privacy
  policy for how long they keep request logs before answering "Ephemeral". On the App
  Store: **Coarse Location**, not linked to the user's identity, not used for tracking,
  App Functionality; confirm the same way.

- Precise location: **not collected** while routing stays on the device. In-house online
  routing (hosted Valinor) will come later; revisit this row before it ships.
- Is all user data encrypted in transit? **Yes**: RevenueCat, the stores and Stadia's
  imagery are HTTPS-only.
- Can users request deletion? **Yes** only once there's a way: a contact address for
  RevenueCat deletion (RevenueCat supports deleting a customer by app user ID). Confirm
  before ticking.

Privacy policy paragraph (draft):

> **Premium features and purchases.** If you subscribe to Cardinal Premium, purchases are
> handled by Google Play, the App Store or Stripe, and managed for us by RevenueCat.
> RevenueCat receives a random identifier created on your device (not your name or any
> account), the store's record of your subscription, and basic device information such as
> the app version and platform, so the app can tell whether your subscription is active. If
> you buy through our web checkout, Stripe and RevenueCat also keep the email address you
> enter, to send receipts and a link to manage your subscription. We don't receive your
> payment details.

Privacy policy paragraph for Satellite (draft):

> **Satellite imagery.** When you show the Satellite map, the app downloads imagery
> directly from Stadia Maps, our imagery provider. Like any website you visit, Stadia
> Maps receives your IP address and the map tiles requested, which show the area of the
> map you're viewing. These requests don't go through us, and no account or identifier
> of yours is sent. Imagery is kept on your device only as long as Stadia Maps allows,
> and is never downloaded for offline use. Stadia Maps' privacy policy applies to the
> data it receives.

## 7. Open testing track (Play)

- [ ] New personal developer accounts (created after 2023-11-13) first need a closed test
      with at least 12 testers opted in for 14 days and production access approved; open
      testing becomes available only after that.
- [ ] Store listing, content rating, target audience, Data safety (section 6), app access
      instructions (say that premium features need a subscription) are complete.
- [ ] Testing → Open testing → Create track release: upload the **Play flavor** AAB
      (`flutter build appbundle --release --flavor play
      --dart-define-from-file=dart_defines.json`, with the Play key, never the Test Store
      key), release name and notes.
- [ ] Countries/regions for the track.
- [ ] Review release → Start rollout to Open testing; it goes through review.
- [ ] Check a purchase from a license tester account on the open track, then the
      subscription appearing in RevenueCat's customer view and a renewal arriving through
      RTDN.
