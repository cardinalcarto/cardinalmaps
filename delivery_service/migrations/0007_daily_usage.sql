-- Only installations with accepted writes have a counter. No map IDs,
-- request contents, IP addresses or read activity. Cleanup runs every 5 min.
CREATE TABLE delivery_daily_usage (
    day date NOT NULL,
    installation text NOT NULL,
    maps bigint NOT NULL CHECK (maps >= 0),
    uploads bigint NOT NULL CHECK (uploads >= 0),
    reports bigint NOT NULL CHECK (reports >= 0),
    PRIMARY KEY (day, installation)
);
REVOKE ALL ON delivery_daily_usage FROM PUBLIC;
