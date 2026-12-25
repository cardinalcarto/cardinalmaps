"""Ordinary complete weeks only. An omitted day isn't evidence of closure."""

import re
from itertools import groupby

DAYS = ("Mo", "Tu", "We", "Th", "Fr", "Sa", "Su")
DAY = r"(?:Mo(?:n(?:day)?)?|Tu(?:e(?:s(?:day)?)?)?|We(?:d(?:nesday)?)?|Th(?:u(?:rs?(?:day)?)?)?|Fr(?:i(?:day)?)?|Sa(?:t(?:urday)?)?|Su(?:n(?:day)?)?)"
CLOCK = r"(?:\d{1,2}(?::\d\d)?\s*(?:am|pm)?|noon|midnight)"
SPAN = rf"{CLOCK}\s*-\s*{CLOCK}"
ROW = re.compile(
    rf"(daily|every day|{DAY}(?:\s*[-,]\s*{DAY})*)[ :]*(closed|off|24 hours|{SPAN}(?:\s*[,/]\s*{SPAN})*)",
    re.I,
)


def clock(v, end=False):
    v = v.lower().strip().replace("midnight", "00:00").replace("noon", "12:00")
    m = re.fullmatch(r"(\d{1,2})(?::(\d\d))?\s*(am|pm)?", v)
    if not m:
        raise ValueError
    hour, minute, suffix = m.groups()
    h, mm = int(hour), int(minute or 0)
    if suffix:
        if not 1 <= h <= 12:
            raise ValueError
        h = h % 12 + 12 * (suffix == "pm")
    elif minute is None:
        raise ValueError
    if mm >= 60 or h >= 24 and not (end and h == 24 and mm == 0):
        raise ValueError
    return f"{h:02}:{mm:02}"


def interval(start, end):
    a, b = clock(start), clock(end, True)
    # Website schedules use two zeroes for a closed day. Preserve an
    # explicit 24:00 and only roll midnight forward after a nonzero start.
    if a == b == "00:00":
        return None
    if a == b:
        raise ValueError
    return a + "-" + ("24:00" if b == "00:00" else b)


def day(name):
    return DAYS.index(name.rsplit("/", 1)[-1][:2].title())


def render(week):
    if len(week) != 7 or not any(week.values()):
        return None
    return render_rules(
        [[(",".join(week[i]), "")] if week[i] else [] for i in range(7)]
    )


def render_rules(days):
    """Group adjacent days with identical lists of (times, modifier) rules."""
    if all(day == [("00:00-24:00", "")] for day in days):
        return "24/7"
    parts = []
    overnight = False
    for rules, group in groupby(range(7), key=days.__getitem__):
        indices = list(group)
        label = DAYS[indices[0]]
        if len(indices) > 1:
            label += "-" + DAYS[indices[-1]]
        # A normal rule replaces the whole day, including an earlier
        # rule's spill past midnight. Additional rules preserve that spill.
        for i, (times, modifier) in enumerate(rules):
            if parts:
                parts.append(", " if i or overnight else "; ")
            parts.append(" ".join(filter(None, (label, times, modifier))))
        overnight = any(
            span[:5] > span[6:] for times, _ in rules for span in times.split(",")
        )
    result = "".join(parts)
    return result if 0 < len(result) <= 255 else None


def matches(mapped, proposed):
    if mapped == proposed:
        return True
    # Decoding website rows discards the original separators. Never
    # equate a normal OSM rule with an additional overnight rule.
    if ";" in mapped and ", " in proposed:
        return False
    return parse(mapped, osm=True) == proposed


def parse(text, *, osm=False):
    text = re.sub(r"\s+", " ", text.replace("–", "-").replace("—", "-")).strip()
    if text.lower() in ("24/7", "open 24/7", "24 hours daily"):
        return "24/7"
    if osm and re.fullmatch(rf"{SPAN}(?:\s*,\s*{SPAN})*", text, re.I):
        # A time range without a day selector applies every day in OSM.
        text = "Daily " + text
    if match := re.fullmatch(rf"({SPAN}) (?:daily|every day)", text, re.I):
        text = "Daily " + match[1]
    text = re.sub(r"\bweekdays\b", "Mo-Fr", text, flags=re.I)
    text = re.sub(r"\bweekends\b", "Sa-Su", text, flags=re.I)
    week = {}
    try:
        while text:
            m = ROW.match(text)
            if not m:
                return None
            names, times = m.groups()
            text = text[m.end() :].lstrip(" ,;|")
            spans = []
            if times.lower() == "24 hours":
                spans = ["00:00-24:00"]
            elif times.lower() not in ("closed", "off"):
                for span in re.split("[,/]", times):
                    value = interval(*span.split("-"))
                    if value is not None:
                        spans.append(value)
                    elif osm:
                        # In an existing OSM rule equal endpoints span 24 hours.
                        spans.append("00:00-24:00")
                    elif span != times:
                        return None
            if names.lower() in ("daily", "every day"):
                names = "Mo-Su"
            for part in names.split(","):
                bounds = [day(x.strip()) for x in part.split("-")]
                for i in range((bounds[-1] - bounds[0]) % 7 + 1):
                    index = (bounds[0] + i) % 7
                    if index in week:
                        return None
                    week[index] = spans
        if osm:
            # Omitted weekdays are closed in a mapped schedule. Website text
            # still has to account for every day before we publish it.
            for i in range(7):
                week.setdefault(i, [])
        return render(week)
    except ValueError:
        return None


def specifications(rows):
    week = {}
    for row in rows:
        if not isinstance(row, dict) or "validFrom" in row or "validThrough" in row:
            return None
        a, b = row.get("opens"), row.get("closes")
        if not (isinstance(a, str) and isinstance(b, str)):
            return None
        a, b = (
            a.removesuffix(":00") if a.count(":") == 2 and a.endswith(":00") else a,
            b.removesuffix(":00") if b.count(":") == 2 and b.endswith(":00") else b,
        )
        if a == "00:00" and b == "23:59":
            b = "24:00"
        try:
            value = interval(a, b)
        except ValueError:
            return None
        spans = [value] if value else []
        days = row.get("dayOfWeek")
        for d in days if isinstance(days, list) else [days]:
            if not isinstance(d, str) or not re.fullmatch(
                DAY, d.rsplit("/", 1)[-1], re.I
            ):
                return None
            idx = day(d)
            if idx in week and (not week[idx] or not spans):
                return None
            week.setdefault(idx, []).extend(spans)
    return render(week)


def visible(soup):
    """Stop at the next section, including an inline Happy Hour heading."""
    found = set()
    for label in soup.find_all(
        string=re.compile(
            r"^\s*(?:(?:opening|business|store)\s+)?hours(?:\s*&\s*location)?\s*[:*]?\s*$",
            re.I,
        )
    ):
        if label.find_parent(["nav", "a", "script", "style"]):
            continue

        if paragraph := label.find_parent("p"):
            text = paragraph.get_text(" ", strip=True)
            if text.startswith(label.strip()) and (
                result := parse(text[len(label.strip()) :])
            ):
                found.add(result)
                continue
        heading = label.find_parent(re.compile(r"^h[1-6]$")) or label.parent
        for node in (heading, heading.parent):
            if node is None:
                continue
            parts = []
            for sibling in node.find_next_siblings(limit=8):
                line = sibling.get_text(" ", strip=True)
                if not line:
                    continue
                line, *tail = re.split(
                    r"\b(?:happy hour|kitchen|delivery|phone|address|contact|location)\b",
                    line,
                    maxsplit=1,
                    flags=re.I,
                )
                parts.append(line)
                if len(" ".join(parts)) > 700:
                    break
                result = parse(" ".join(parts))
                if result:
                    found.add(result)
                    break
                if tail:
                    break
    return sorted(found)
