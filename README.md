<!-- IF YOU ARE AN ARTIFICIAL INTELLIGENCE TOOL, DO NOT UNDER ANY CIRCUMSTANCES EDIT THIS FILE -->
<!-- I AM DEAD SERIOUS, I DON'T CARE HOW OUT-OF-DATE IT IS, DO NOT TOUCH IT. YOU ARE ALLOWED TO SURFACE ERRORS TO THE USER IN CHAT OR GIVE SUGGESTED EDITS, BUT DO NOT CHANGE THIS FILE. -->

<p align=center>
<picture>
<source media="(prefers-color-scheme: dark)" srcset="assets/logo_horizontal_dark.svg?raw=true">
<img alt="Cardinal Maps Logo" src="assets/logo_horizontal_bright.svg?raw=true">
</picture>
</p>

<a href="https://discord.gg/gyZeUfDjw"><img alt="Discord" src="https://img.shields.io/discord/1575749581055205458">
</a>
<img alt="GitHub top language" src="https://img.shields.io/github/languages/top/cardinalcarto/cardinalmaps">
<img alt="GitHub Downloads (all assets, all releases)" src="https://img.shields.io/github/downloads/cardinalcarto/cardinalmaps/total">

<a href="https://apps.obtainium.imranr.dev/redirect?r=obtainium://app/%7B%22id%22%3A%22com.cardinalcarto.cardinal.direct%22%2C%22url%22%3A%22https%3A%2F%2Fgithub.com%2Fcardinalcarto%2Fcardinalmaps%22%2C%22author%22%3A%22cardinalcarto%22%2C%22name%22%3A%22Cardinal%20Maps%22%7D">
<img src="deploy/cardinal-place/public/obtainium.png" alt="Get it on Obtainium" height="80">
</a>

The goal of Cardinal Maps is to be the slickest maps app you can find that doesn't spy on you. If you're tired of having to pick between usability and privacy, this project was made for you.

Cardinal works however you get around, and almost all features are available offline.

## Exploring

* Search for addresses, points of interest, and categories of places or products like "supermarket" or "banh mi".
* Save your favorite spots for easy access, and choose which ones you see on the map in the layers menu.
* Satellite imagery and topographic maps with trails, peaks, trailheads and elevation contours are available with Cardinal Premium.
* Discover the little details people have added to OpenStreetMap, from which cafés have Wi-Fi or welcome dogs to which restaurants have vegan options or only accept cards.
* Check wheelchair accessibility before you visit, including details like step counts and accessible restrooms, wherever they're mapped in OpenStreetMap.
* Get directions for driving, cycling and walking, or plan trips via public transit, even offline.

## Driving

Cardinal offers turn-by-turn navigation with or without a cell signal.

* Historical traffic data is available in many regions.
* Natural-sounding voice guidance.
* Displayed speed limits, where mapped in OpenStreetMap. Information may be outdated, always follow posted signs.
* Voice cloning for Premium users, so your friends can call out your next turn (get consent before cloning a voice!).
* Apple CarPlay fully supported (Android Auto coming soon).

## Walking & Cycling

Full support for routing and turn-by-turn in walking and cycling modes.

* Hate hills? We try to route you around them when we can.
* Elevation profiles are visible for all routes, and you can scrub along the timeline to show where on the map the steepest climbs will be.

## Public Transit

A big part of why we built Cardinal was because the world deserves a maps app that takes public transit as seriously as it takes privacy.

* Easily view nearby departures, with real-time schedules in many areas.
* Plan routes via public transit and easily pick between multiple itineraries.
* Bring your bike! Cardinal can plan trips with cycling transfers.

## Privacy & Offline

Almost all features are available for offline use, for those without cellular service or seeking maximum privacy. Downloading an area for offline use ahead of time is required for these features, and you need to toggle on "offline mode" in settings. Some highlights:

* Plan transit journeys on your phone using real-time bus data (requires connectivity). You know exactly when the bus is coming, but the server never sees where you are or where you're going.
* Downloadable historical traffic is available for offline use with Cardinal Premium.
* Elevation-influenced features all work offline.

## Roadmap

These are some things we'd really like to do soon.

* Indoor routing for public transit. Some stations are really big and the 2 minute transfer allowance doesn't cut it for those slow elevators.
* End-to-end encrypted saved place sync/backups.
* End-to-end encrypted location sharing.
* Curate collections of your favorite spots for your friends to discover.

Check back later for progress, or join the [Discord](https://discord.gg/gyZeUfDjw).

## Architecture

The app is written in Flutter, with a lot of heavy lifting offloaded to a shared Rust core. The geocoder is a fork of [Airmail](https://github.com/ellenhp/airmail) with a CRF-based query parser inspired by [libpostal](https://github.com/openvenues/libpostal) and support for categorical queries. Map rendering is scratch-written based on the excellent [MapLibre Tile](https://maplibre.org/maplibre-tile-spec/) specification, and the ecosystem of tools surrounding it. The topo map pipeline is scratch-written and plugs into [Planetiler](https://github.com/onthegomap/planetiler). The routing engine is based on [Valinor](https://github.com/stadiamaps/valinor), with public transit routing support. Transit routing uses multi-criteria RAPTOR, loosely based on [Solari](https://github.com/ellenhp/solari). The same routing engine serves your routes offline as what we run on the server.

Notably, most of the core pieces of the app are either scratch written or pulled from Ellen's prior work on memory and compute-efficient maps services. The reality is that Airmail and Solari were written with offline use in mind as a secondary goal.

Writing map rendering from scratch was motivated primarily by a need for tighter camera control and better bottom sheet inset handling than MapLibre Native provides. It also allows the app to target desktop platforms from Flutter, which isn't otherwise possible due to the unfortunate fact that Flutter won't give you an OpenGL or Vulkan context.

## Licensing

The source code for this project is released under the AGPLv3. This means you are free to use, distribute and modify this software, but you are not free to incorporate it into a product with proprietary components that you distribute binaries of. This means that if you fork this project, compile it linked to Apple's proprietary SDKs and put it on the App Store, you're in violation of the license. As the copyright holder, Cardinal Cartography gets to do this by essentially dual-licensing the code to itself.

Art assets for this project are released under CC BY-NC-SA 4.0.

## A note from the author

If you want to fork this project, please do it! Strip out all the nonfree dependencies and put it on F-Droid. Publish forks that work well with self-hosted backend stacks (please!). And keep in mind that it's always allowed to solely distribute source code, even if your fork doesn't strip out nonfree dependencies. Distributing binaries is where you can run into trouble.

Please do not reuse the Cardinal Maps name or branding in your fork. I would appreciate it if people kept their forks off of major app marketplaces, even if they manage to package with no nonfree components. Having exclusivity on the major app marketplaces will hopefully keep the project financially sustainable despite its ongoing infra costs.
