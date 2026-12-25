import json
from pathlib import Path
import socket
import sqlite3
import tempfile
import time
import unittest
from unittest.mock import AsyncMock, Mock

from crawler import store, hours, qwen
from crawler.__main__ import run
from crawler.extract import extract, valid_phone
from crawler.web import Response, Skip, Web, absolute, public_socket, session, site_key


def html(text):
    return Response(200, text.encode())


def ld(**props):
    return '<script type="application/ld+json">' + json.dumps(props) + "</script>"


class Metadata(unittest.TestCase):
    def test_invalid_link_does_not_poison_other_fields(self):
        page = html(
            ld(priceRange="$$", hasMenu="https://bad host.example/menu")
            + '<a href="https://shop.example /order">Order online</a>'
            + '<a href="/book a table">Reserve</a>'
        )
        data, _ = extract(page, "https://shop.example/")
        self.assertEqual(
            data["facts"],
            {
                "price_range": "$$",
                "reservation": "yes",
                "website:reservation": "https://shop.example/book%20a%20table",
            },
        )
        for host in (
            "bad host.example",
            "bad|host.example",
            "foo.999",
            "256.1.1.1",
            "a..b",
        ):
            self.assertIsNone(absolute("https://" + host))
        self.assertEqual(
            absolute("https://café.example"), "https://xn--caf-dma.example"
        )
        self.assertEqual(absolute("https://[2001:db8::1]/"), "https://[2001:db8::1]/")

    def test_midnight_closures_agree_across_website_formats(self):
        for page in (
            ld(openingHours=["Mo-Fr 09:00-17:00", "Sa-Su 00:00-00:00"]),
            ld(
                openingHoursSpecification=[
                    dict(dayOfWeek=list(hours.DAYS[:5]), opens="09:00", closes="17:00"),
                    dict(dayOfWeek=["Sa", "Su"], opens="00:00", closes="00:00"),
                ]
            ),
            "<h2>Hours</h2><p>Mo-Fr 09:00-17:00 Sa-Su 00:00-00:00</p>",
        ):
            data, _ = extract(html(page), "https://shop.example/")
            self.assertEqual(data["facts"]["opening_hours"], "Mo-Fr 09:00-17:00")
        self.assertIsNone(hours.parse("Daily 00:00-00:00"))
        self.assertIsNone(hours.parse("Daily 00:00-00:00,09:00-17:00"))
        self.assertEqual(hours.parse("Daily 00:00-24:00"), "24/7")
        self.assertEqual(hours.parse("Daily 18:00-00:00"), "Mo-Su 18:00-24:00")
        mapped = "Mo-Fr 09:00-17:00; Sa-Su 00:00-00:00"
        self.assertFalse(hours.matches(mapped, "Mo-Fr 09:00-17:00"))
        self.assertTrue(hours.matches(mapped, "Mo-Fr 09:00-17:00; Sa-Su 00:00-24:00"))

    def test_price_tiers_only(self):
        for price in (
            "$",
            "$$",
            "$$$",
            "$$$$",
            "$$$$$",
            "$-$$",
            "$$ - special",
            "$120",
            "Call us",
            "N/A",
        ):
            with self.subTest(price=price):
                data, _ = extract(html(ld(priceRange=price)), "https://example.org")
                expected = price if price in ("$", "$$", "$$$", "$$$$") else None
                self.assertEqual(data["facts"].get("price_range"), expected)

    def test_phone_links_and_numbering_plans(self):
        page = html(
            '<a href="tel://800-233-2328">Call</a>' + ld(telephone="not a number")
        )
        data, _ = extract(page, "https://example.org")
        self.assertEqual(data["facts"]["contact:phone"], "800-233-2328")
        self.assertTrue(valid_phone("+44 20 7946 0018"))
        self.assertTrue(valid_phone("020 7946 0018", "gb"))
        self.assertTrue(valid_phone("(206) 555-1234"))
        self.assertFalse(valid_phone("123-456-7890", "US"))
        for bad in (
            "//800-233-2328",
            "+999123456789",
            "0000000",
            "12345",
            "1234567890123456",
            "206--555-1234",
            "(206 555-1234",
            "2065551234 ext 5",
        ):
            with self.subTest(bad=bad):
                self.assertFalse(valid_phone(bad))

    def test_walk_in_week_and_service_notes(self):
        note = "Kitchen closes at 8pm"
        text = "Saturday: by appointment. Sunday closed. Kitchen closes at 8pm."
        week = dict(zip(hours.DAYS, ["09:00-12:00,13:00-17:00"] * 5 + ["off", "off"]))
        week["Sa"] = [dict(time=None, state="unknown", comment="By appointment")]
        self.assertEqual(
            qwen.decode(json.dumps(dict(week=week, notes=[note])), text),
            {
                "opening_hours": 'Mo-Fr 09:00-12:00,13:00-17:00; Sa "by appointment"',
                "opening_hours:notes": note,
            },
        )
        restricted = [
            dict(time="10:00-18:00", state="unknown", comment="by appointment")
        ]
        week = dict(zip(hours.DAYS, [restricted] * 5 + ["off", "off"]))
        self.assertEqual(
            qwen.parse_week(week, text), 'Mo-Fr 10:00-18:00 "by appointment"'
        )

    def test_visit_instructions_without_schedule(self):
        for instruction in [
            "Please call ahead.",
            "Ring the doorbell for after hours access.",
            "Use the side entrance.",
        ]:
            info, _ = extract(
                html(f"<p>{instruction}</p>"), "https://clinic.org/", for_model=True
            )
            result = qwen.decode(
                json.dumps(dict(week=None, notes=[instruction])),
                info["context"]["text"],
            )
            self.assertEqual(result, {"opening_hours:notes": instruction})

    def test_general_notes_keep_different_cutoffs_and_arrival_instructions(self):
        notes = [
            "Kitchen closes at 9 PM Sunday through Thursday and 10 PM Friday and Saturday.",
            "Please call ahead.",
            "Use the side entrance.",
            "Check in at the host stand.",
        ]
        reply = dict(week=dict.fromkeys(hours.DAYS, "11:00-23:00"), notes=notes)
        self.assertEqual(
            qwen.decode(json.dumps(reply), " ".join(notes)),
            {
                "opening_hours": "Mo-Su 11:00-23:00",
                "opening_hours:notes": "; ".join(notes),
            },
        )

    def test_mixed_service_and_kitchen(self):
        text = "Reservations required. Bar service only. Private event."
        week = dict.fromkeys(hours.DAYS, "off")
        week["Th"] = [
            dict(time="11:00-17:00", state="open"),
            dict(time="17:00-22:00", state="unknown", comment="Reservations required"),
        ]
        week["Fr"] = [
            dict(time="11:00-21:00", state="open"),
            dict(time="21:00-23:00", state="open", comment="Bar service only"),
        ]
        week["Sa"] = [dict(time=None, state="off", comment="Private event")]
        note = "Kitchen hours Thursday 11am to 10pm, Friday 11am to 9pm."
        self.assertEqual(
            qwen.decode(json.dumps(dict(week=week, notes=[note])), text + " " + note),
            {
                "opening_hours": 'Th 11:00-17:00, Th 17:00-22:00 "Reservations required"; '
                'Fr 11:00-21:00, Fr 21:00-23:00 open "Bar service only"; Sa off "Private event"',
                "opening_hours:notes": note,
            },
        )

    def test_qwen_midnight_closure_in_mixed_week(self):
        week = dict.fromkeys(hours.DAYS, "09:00-17:00")
        for sunday in ("00:00-00:00", [{"time": "00:00-00:00", "state": "open"}]):
            week["Su"] = sunday
            self.assertEqual(qwen.parse_week(week, ""), "Mo-Sa 09:00-17:00")
        for sunday in ("09:00-09:00", "00:00-00:00,10:00-14:00"):
            week["Su"] = sunday
            self.assertIsNone(qwen.parse_week(week, ""))

    def test_reject_invalid_or_unsupported_model_output(self):
        text = 'By appointment. Say "hi" here. Kitchen closes early.'
        for day in [
            [dict(time="09:00-12:00", state="unknown", comment="Invented")],
            [dict(time=None, state="open", comment="By appointment")],
            [dict(time=None, state="unknown", comment='Say "hi" here')],
            [dict(time="09:00-10:00", state="other")],
            [dict(time="09:00-10:00", state="unknown")],
            "08:00-12:00,11:00-14:00",
            "12:00-02:00,15:00-17:00",
            "09:00-17:00; Sa 24/7",
        ]:
            week = dict.fromkeys(hours.DAYS, "10:00-17:00")
            week["Mo"] = day
            self.assertIsNone(qwen.parse_week(week, text), day)
        for bad in [
            {"Mo": "off"},
            *(
                dict.fromkeys(hours.DAYS, x)
                for x in ("00:00-00:00", "off", "25:00-26:00")
            ),
        ]:
            self.assertNotIn(
                "opening_hours", qwen.decode(json.dumps(dict(week=bad, notes=[])), text)
            )
        for bad in ["Invented time", "https://example.org", "x" * 256, "<a>"]:
            self.assertEqual(
                qwen.decode(
                    json.dumps(dict(week=None, notes=[bad])),
                    text + " " + (bad if bad != "Invented time" else ""),
                ),
                {},
            )

    def test_model_cannot_reinstate_stale_metadata_over_visible_hours(self):
        visible = "Mo-We 16:00-21:00; Th 11:00-21:00; Fr-Sa 11:00-22:00; Su 11:00-20:00"
        stale = "Mo-Th 16:00-21:00; Fr-Sa 11:00-22:00; Su 11:00-20:00"
        note = "Ovens off 30 min before close, slices only for last 30 min."
        page = dict(
            visible=[visible],
            structured=[stale],
            qwen={"opening_hours": stale, "opening_hours:notes": note},
        )
        self.assertEqual(
            store.hours_fields(page),
            {"opening_hours": visible, "opening_hours:notes": note},
        )

    def test_brix_ordinary_week(self):
        data, _ = extract(
            html("""
        <h3>Hours</h3><p><strong>6am – 7pm Daily</strong></p>
        <p>Indoor Seating</p><p>Cash not accepted</p>
        <p>❄️Holiday Hours❄️</p><p>December 24th 6am – 4pm</p>
        <p>December 25th CLOSED</p>"""),
            "https://example.org/brix",
        )
        self.assertEqual(data["visible"], ["Mo-Su 06:00-19:00"])
        self.assertIsNone(hours.parse("6am – 7pm Daily except holidays"))
        self.assertIsNone(hours.parse("Weekdays 6am – 4pm"))

    def test_ad_markers(self):
        page = html("""
        <script src="//pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?client=ca-pub-1234567890123456"></script>
        <ins class="adsbygoogle" data-ad-client="ca-pub-1234567890123456"></ins>
        <ins class="adsbygoogle" data-ad-client="ca-pub-1234567890123456"></ins>
        <script src="https://securepubads.g.doubleclick.net/tag/js/gpt.js"></script>
        <script>googletag.defineSlot("foo")</script>
        <script src="//cdn.taboola.com/libtrc/sample/loader.js"></script>
        <div class="OUTBRAIN" data-widget-id="test"></div>""")
        _, ads = extract(page, "https://example.org")
        self.assertEqual(len(ads), 6)
        self.assertEqual(
            {s[0] for s in ads},
            {"adsense", "google-publisher-tag", "taboola", "outbrain"},
        )
        self.assertEqual([s[2] for s in ads if s[2]], ["ca-pub-1234567890123456"] * 2)

    def test_analytics_are_not_ads(self):
        page = html("""
        <script src="https://www.googletagmanager.com/gtag/js?id=AW-123"></script>
        <script src="//pagead2.googlesyndication.com.example.org/pagead/js/adsbygoogle.js"></script>
        <script src="//www.google-analytics.com/analytics.js"></script>
        <p>googletag.defineSlot()</p>""")
        self.assertEqual(extract(page, "https://example.org")[1], [])

    def test_lost_lake_layout(self):
        page = html(
            ld(
                openingHours="Mo-Su 16:00-02:00",
                telephone="(206) 555-1234",
                email="a@example.org",
                sameAs=["https://instagram.com/example"],
                priceRange="$$",
                paymentAccepted="Visa, cash, Apple Pay",
                acceptsReservations=True,
                logo="/logo.png",
                image={"url": "/inside.jpg"},
            )
            + """<h1><strong>HOURS </strong></h1>
                  <h3><strong>Sun-Wed</strong> 7am-12am <strong>THURS</strong> 7AM-2AM <strong>FRI-SAT</strong> 7AM-3AM
                  <strong><br>Happy hour</strong> 7AM-8AM</h3>
                  <a href="/food">Food</a><a href="/orders">Order Online</a><a href="/book">Reserve</a>"""
        )
        data, _ = extract(page, "https://example.org")
        self.assertEqual(data["structured"], ["Mo-Su 16:00-02:00"])
        self.assertEqual(
            data["facts"],
            {
                "opening_hours": "Mo-We 07:00-24:00; Th 07:00-02:00, Fr-Sa 07:00-03:00, Su 07:00-24:00",
                "contact:instagram": "https://instagram.com/example",
                "contact:phone": "(206) 555-1234",
                "contact:email": "a@example.org",
                "payment:cash": "yes",
                "payment:visa": "yes",
                "payment:apple_pay": "yes",
                "price_range": "$$",
                "reservation": "yes",
                "website:menu": "https://example.org/food",
                "website:orders": "https://example.org/orders",
                "website:reservation": "https://example.org/book",
            },
        )
        self.assertEqual(
            data["images"],
            [
                ("logo", "https://example.org/logo.png"),
                ("photo", "https://example.org/inside.jpg"),
            ],
        )

    def test_overnight_rule_separator_is_significant(self):
        week = "Mo-Fr 12:00-02:00, Sa-Su 12:00-03:00"
        self.assertTrue(hours.matches(week, week))
        self.assertFalse(hours.matches(week.replace(", ", "; "), week))

    def test_complete_weeks(self):
        self.assertIsNone(hours.parse("11:00-21:15"))
        self.assertEqual(hours.parse("11:00-21:15", osm=True), "Mo-Su 11:00-21:15")
        self.assertIsNone(hours.parse("Mo-Fr 09:00-17:00"))
        self.assertEqual(
            hours.parse("Mo-Fr 09:00-17:00", osm=True), "Mo-Fr 09:00-17:00"
        )
        self.assertEqual(
            hours.parse("Mon-Fri 9am-5pm Sat-Sun Closed"), "Mo-Fr 09:00-17:00"
        )
        self.assertEqual(
            hours.specifications(
                [dict(dayOfWeek=list(hours.DAYS), opens="00:00", closes="23:59")]
            ),
            "24/7",
        )
        self.assertIsNone(
            hours.specifications(
                [
                    dict(
                        dayOfWeek=list(hours.DAYS),
                        opens="00:00",
                        closes="23:59",
                        validThrough="2030",
                    )
                ]
            )
        )

    def test_normalization(self):
        self.assertEqual(
            site_key("https://www.example.org/a/?utm_source=osm&store=1"),
            site_key("http://example.org/a?store=1"),
        )
        self.assertNotEqual(
            site_key("https://example.org/a"), site_key("https://example.org/b")
        )
        self.assertTrue(store.spread([(0, 0), (-0.003, 0), (0.003, 0)]))
        self.assertFalse(store.spread([(179.999, 0), (-179.999, 0)]))


class Fake:
    def __init__(self, results):
        self.results = results
        self.calls = []

    async def get(self, url, limit):
        self.calls.append(url)
        return self.results[url]


class Crawl(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "state.sqlite"
        self.catalog = self.path.with_name("catalog.sqlite")
        self.db = store.connect(self.path)
        self.addCleanup(self.db.close)

    def seed(self, rows):
        src = sqlite3.connect(self.catalog)
        src.executescript("""CREATE TABLE meta(generation); INSERT INTO meta VALUES('planet');
          CREATE TABLE objects(id INTEGER PRIMARY KEY,poi,osm,version,x,y,tags);""")
        for i, (x, tags) in enumerate(rows, 1):
            src.execute(
                "INSERT INTO objects VALUES(?,?,?,1,?,0,?)",
                (i, i, "node/" + str(i), x, json.dumps(list(tags.items())).encode()),
            )
        src.commit()
        src.close()
        store.seed(self.db, self.catalog)

    async def test_qwen_notes_export_even_when_week_matches(self):
        url = "https://cafe.org/"
        week = "Mo-Fr 09:00-17:00"
        note = "Kitchen closes early"
        restricted = week + '; Sa "By appointment"'
        urls = [url + str(i) for i in range(8)]
        self.seed(
            [
                (0, {"website": urls[0], "opening_hours": week}),
                (
                    0,
                    {
                        "website": urls[1],
                        "opening_hours": week + '; Sa "by appointment"',
                    },
                ),
                (
                    0,
                    {
                        "website": urls[2],
                        "opening_hours": 'Mo-Fr 10:00-18:00 "by appointment"',
                    },
                ),
                (0, {"website": urls[3], "opening_hours": "24/7; PH off"}),
                (0, {"website": urls[4], "opening_hours:notes": "Mapper note"}),
                (0, {"website": urls[5], "opening_hours": "24/7"}),
                (0, {"website": urls[6], "opening_hours": week}),
                (
                    0,
                    {
                        "website": urls[7],
                        "opening_hours": restricted,
                        "source:opening_hours": urls[7],
                    },
                ),
            ]
        )
        page = html(
            ld(openingHours="24/7")
            + "<p>Hours Monday-Friday 9am-5pm. Saturday: By appointment. Kitchen closes early</p>"
        )
        web = Fake({u: (u, page) for u in urls})

        async def answer(tags, final, context):
            self.assertIn(note, context["text"])
            if final == urls[5]:
                return {}
            if final in (urls[1], urls[6], urls[7]):
                # An older SQLite queue may still contain a separate kitchen field.
                return {
                    "opening_hours": restricted,
                    "opening_hours:notes": note,
                    "opening_hours:kitchen": week,
                }
            return {"opening_hours": week, "opening_hours:notes": note}

        model = Mock(extract=AsyncMock(side_effect=answer))
        await run(self.db, web, model=model)
        rows = [r["fields"] for r in store.observations(self.db)]
        self.assertEqual(
            rows[0], {"opening_hours:notes": {"value": note, "source": urls[0]}}
        )
        self.assertNotIn("opening_hours", rows[1])
        self.assertNotIn("opening_hours", rows[2])
        self.assertEqual(
            rows[6]["opening_hours:notes"], {"value": note, "source": urls[6]}
        )
        self.assertNotIn("opening_hours:kitchen", rows[6])
        for i in [6, 7]:
            self.assertEqual(
                rows[i]["opening_hours"], {"value": restricted, "source": urls[i]}
            )
        self.assertNotIn("opening_hours", rows[3])
        self.assertNotIn("opening_hours:notes", rows[4])
        self.assertEqual(rows[5], {})

    async def test_qwen_outage_can_resume(self):
        url = "https://shop.org"
        self.seed([(0, {"website": url})])
        web = Fake({url: (url, html("<p>By appointment only</p>"))})
        model = Mock(extract=AsyncMock(side_effect=RuntimeError("local server down")))
        with self.assertRaisesRegex(RuntimeError, "server down"):
            await run(self.db, web, model=model)
        self.assertEqual(
            self.db.execute("select state from sites").fetchone(), ("pending",)
        )
        model.extract = AsyncMock(
            return_value={"opening_hours:notes": "By appointment only"}
        )
        await run(self.db, web, model=model)
        self.assertEqual(
            next(store.observations(self.db))["fields"],
            {"opening_hours:notes": {"value": "By appointment only", "source": url}},
        )

    async def test_only_listed_page_supplies_hours_even_with_matching_branch(self):
        home = "https://x.org/"
        self.seed(
            [(0, {"website": home, "branch": "Alley 24", "name": "Cafe - Alley 24"})]
        )
        page = html(
            '<a href="/alley">Alley 24</a><a href="/hours">Hours</a><p>Please call ahead.</p>'
        )
        web = Fake({home: (home, page)})
        model = Mock(
            extract=AsyncMock(
                return_value={"opening_hours:notes": "Please call ahead."}
            )
        )
        await run(self.db, web, model=model)
        self.assertEqual(web.calls, [home])
        model.extract.assert_awaited_once()
        # Queues from earlier builds may have cached accepted page links.
        legacy = dict(
            decision="accepted",
            final_url=home + "alley",
            visible=["24/7"],
            structured=[],
        )
        self.db.execute(
            "update sites set evidence=json_set(evidence,'$.followup',json(?))",
            (json.dumps(legacy),),
        )
        row = next(store.observations(self.db))
        self.assertEqual([source["url"] for source in row["sources"]], [home])
        self.assertEqual(
            row["fields"],
            {"opening_hours:notes": {"value": "Please call ahead.", "source": home}},
        )

    def test_pizza_inline_and_equivalent_week(self):
        page = "https://x.org/restaurant"
        data, _ = extract(
            html(
                ld(openingHours="Mo-Th 16:00-21:00; Fr-Sa 11:00-22:00; Su 11:00-20:00")
                + """
            <div><p>Phone 206.343.1415</p>
            <p><strong>HOURS*<br/></strong>Monday: 4 pm - 9 pm<br/>Tuesday: 4 pm - 9 pm<br/>
            Wednesday: 4 pm - 9 pm<br/>Thursday: 11 am - 9 pm<br/>Friday: 11 am - 10 pm<br/>
            Saturday: 11 am - 10 pm<br/>Sunday: 11 am - 8 pm</p></div>"""
            ),
            page,
        )
        mapped = "Mo-We 16:00-21:00; Th 11:00-21:00; Fr,Sa 11:00-22:00; Su 11:00-20:00"
        self.assertTrue(hours.matches(mapped, data["facts"]["opening_hours"]))
        self.assertIn("Th 11:00", data["visible"][0])

    async def test_export_validates_cached_fields_and_only_adds_missing_socials(self):
        url = "https://shop.org"
        self.seed(
            [
                (
                    0,
                    {
                        "website": url,
                        "addr:country": "US",
                        "instagram": "mapped",
                        "contact:facebook": "mapped",
                    },
                )
            ]
        )
        page = html(
            ld(
                telephone="123-456-7890",
                sameAs=[
                    "https://instagram.com/shop",
                    "https://facebook.com/shop",
                    "https://youtube.com/shop",
                ],
            )
        )
        await run(self.db, Fake({url: (url, page)}))
        self.db.execute(
            "update sites set evidence=json_set(evidence,'$.facts.price_range','Call today')"
        )
        fields = next(store.observations(self.db))["fields"]
        self.assertEqual(
            fields,
            {"contact:youtube": {"source": url, "value": "https://youtube.com/shop"}},
        )

    async def test_export_rechecks_cached_links_and_source_urls(self):
        urls = ["https://x.org/1", "https://x.org/2"]
        self.seed([(0, {"website": url}) for url in urls])
        await run(self.db, Fake({u: (u, html(ld(priceRange="$"))) for u in urls}))
        self.db.execute("""UPDATE sites SET evidence=json_set(evidence,
          '$.facts."website:menu"', 'https://bad host.example/menu',
          '$.facts."contact:twitter"', 'https://bad host.example/profile')""")
        self.db.execute(
            "UPDATE sites SET final_url='https://bad host.example/' WHERE url=?",
            (urls[1],),
        )
        (row,) = store.observations(self.db)
        self.assertEqual(
            row["fields"], {"price_range": {"value": "$", "source": urls[0]}}
        )

    async def test_refresh_changed_appointment_hours_from_enriched_catalog(self):
        old = 'Mo-Fr 10:00-16:00 "By appointment"'
        new = 'Mo-Fr 11:00-17:00 "By appointment"'
        urls = ["https://x.org/1", "https://x.org/2"]
        self.seed(
            [
                (
                    0,
                    {
                        "website": urls[0],
                        "opening_hours": old,
                        "source:opening_hours": urls[0],
                    },
                ),
                (
                    0,
                    {
                        "website": urls[1],
                        "opening_hours": old,
                        "source:opening_hours": "survey",
                    },
                ),
            ]
        )
        model = Mock(extract=AsyncMock(return_value={"opening_hours": new}))
        await run(
            self.db,
            Fake({u: (u, html("Hours by appointment")) for u in urls}),
            model=model,
        )
        refreshed, mapped = store.observations(self.db)
        self.assertEqual(
            refreshed["fields"]["opening_hours"], {"value": new, "source": urls[0]}
        )
        self.assertEqual(mapped["fields"], {})

    async def test_unparsed_calendar_rules_survive_export(self):
        url = "https://x.org/"
        self.seed(
            [
                (
                    0,
                    {
                        "website": url,
                        "opening_hours": "Mo-Su 08:00-19:00; easter -2 days off",
                    },
                )
            ]
        )
        await run(
            self.db, Fake({url: (url, html(ld(openingHours="24/7", priceRange="$")))})
        )
        self.assertEqual(
            set(next(store.observations(self.db))["fields"]), {"price_range"}
        )

    async def test_refresh_keeps_sourced_fields_and_osm_holiday_exceptions(self):
        self.seed(
            [
                (
                    0,
                    {
                        "website": "https://x.org",
                        "price_range": "$$",
                        "source:price_range": "https://x.org",
                        "opening_hours": "Mo-Su 08:00-19:00; PH off",
                    },
                )
            ]
        )
        page = html(ld(priceRange="$$", openingHours="24/7"))
        await run(self.db, Fake({"https://x.org": ("https://x.org", page)}))
        row = next(store.observations(self.db))
        self.assertEqual(
            row["fields"], {"price_range": {"value": "$$", "source": "https://x.org"}}
        )

    async def test_shared_and_wrong_location(self):
        self.seed(
            [
                (0, {"website": "http://www.shop.org/"}),
                (0.01, {"contact:website": "https://shop.org"}),
                (0, {"website": "https://a.org"}),
                (0.01, {"website": "https://b.org"}),
                (0, {"website": "https://c.org"}),
            ]
        )
        page = html(ld(logo="/logo.gif", geo=dict(latitude=1, longitude=1)))
        fake = Fake(
            {
                "https://a.org": ("https://destination.org", page),
                "https://b.org": ("https://destination.org", page),
                "https://c.org": ("https://c.org", page),
            }
        )
        await run(self.db, fake)
        self.assertEqual(len(fake.calls), 3)
        self.assertEqual(
            self.db.execute(
                "select count(*) from sites where state='shared'"
            ).fetchone()[0],
            3,
        )
        self.assertEqual(list(store.observations(self.db)), [])
        self.assertEqual(list(self.db.execute("select * from media")), [])

    def test_legacy_sweep_adds_endpoint_without_losing_progress(self):
        old = self.path.with_name("old.sqlite")
        with sqlite3.connect(old) as db:
            db.execute(
                "CREATE TABLE sweep(generation TEXT PRIMARY KEY, cursor INTEGER, phase TEXT, bucket TEXT)"
            )
            db.execute("INSERT INTO sweep VALUES('pilot',7,'ready','bucket')")
        db.close()
        db = store.connect(old)
        self.addCleanup(db.close)
        self.assertEqual(
            db.execute("SELECT * FROM sweep").fetchone(),
            ("pilot", 7, "ready", "bucket", None),
        )

    async def test_resume_and_export(self):
        self.seed(
            [
                (
                    0,
                    {
                        "website": "https://x.org",
                        "phone": "1234567",
                        "payment:cash": "no",
                    },
                ),
                (0, {"website": "https://y.org"}),
            ]
        )
        final = "https://x.org/branch"
        page = html(
            ld(
                telephone="9999999",
                paymentAccepted="cash",
                priceRange="$$",
                logo="/logo.gif",
            )
            + '<ins class="adsbygoogle" data-ad-client="ca-pub-1234567890123456"></ins>'
        )
        web = Fake(
            {
                "https://x.org": (final, page),
                "https://y.org": ("https://y.org", html("hello")),
                "https://x.org/logo.gif": (
                    "https://x.org/logo.gif",
                    Response(200, b"GIF89a..."),
                ),
            }
        )
        s3 = Mock()
        s3.meta.endpoint_url = "https://one.example/"
        await run(self.db, web, limit=1)
        with self.assertRaises(ValueError):
            list(store.observations(self.db))
        db = store.connect(self.path)
        self.addCleanup(db.close)
        await run(db, web, "bucket", s3)
        s3.meta.endpoint_url = "https://two.example"
        with self.assertRaisesRegex(ValueError, "same media endpoint"):
            await run(db, web, "bucket", s3)
        s3.meta.endpoint_url = "https://one.example"
        await run(db, web, "bucket", s3)
        db.execute("UPDATE sweep SET endpoint=NULL")
        with self.assertRaisesRegex(ValueError, "legacy media uploads"):
            await run(db, web, "bucket", s3)
        self.assertEqual(len(web.calls), 3)
        self.assertEqual(
            list(db.execute("select final_url,publisher from ad_sites")),
            [(final, "ca-pub-1234567890123456")],
        )
        s3.put_object.assert_called_once()
        self.assertEqual(
            list(store.observations(db))[0]["fields"],
            {"price_range": {"value": "$$", "source": final}},
        )

    async def test_robots_redirect_and_rate(self):
        async with session("https://example.org/bot") as http:
            self.assertIn("CardinalPOI", http.headers["User-Agent"])
        for addr in (
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "::1",
            "::ffff:127.0.0.1",
        ):
            with self.assertRaises(OSError):
                public_socket((socket.AF_INET, socket.SOCK_STREAM, 0, "", (addr, 80)))
        calls = []

        class Client:
            def get(self, url, allow_redirects):
                calls.append((url, time.monotonic()))
                response = Mock()
                response.status = 302 if url == "https://a.org/" else 200
                response.headers = {"Location": "https://b.org/private"}

                async def content(size):
                    yield b"User-agent: *\nDisallow: /private"

                response.content.iter_chunked = content
                from contextlib import nullcontext

                return nullcontext(response)

        web = Web(Client(), 50, 100)
        with self.assertRaisesRegex(Skip, "robots denied"):
            await web.get("https://a.org/", 1024)
        self.assertEqual(
            [u for u, _ in calls],
            ["https://a.org/robots.txt", "https://a.org/", "https://b.org/robots.txt"],
        )
        self.assertGreaterEqual(calls[1][1] - calls[0][1], 0.019)
        self.assertGreaterEqual(calls[2][1] - calls[1][1], 0.009)
