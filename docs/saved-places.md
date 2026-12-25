# Saved places export

Open **Saved places → More options → Export all** at the top level.

- On Android, tap **Save JSON** and choose a filename and folder in the system
  file picker. Choose **Downloads** to keep a copy on your device.
- On iOS, tap **Share JSON** and choose an app in the share sheet.

The suggested filename is `cardinal-saved-places.json`.
The file is plain text and includes private notes, precise locations and timestamps.
Use only apps you trust to save or open this backup.

Cardinal reads the data on this device, including any partial or offline place
records. Export works without a network connection. No search history or
unsaved places are included.

## Reading the file

The [example](saved-places-v1.example.json) follows the
[version 1 JSON Schema](saved-places-v1.schema.json). Open the UTF-8 file as
GeoJSON to plot one point per distinct place. Keep the original file for a
full restore because GIS tools may discard extra fields when saving.

This Python example prints each saved copy, including dropped pins.

```python
import json

with open("cardinal-saved-places.json", encoding="utf-8") as file:
    saved = json.load(file)

for feature in saved["features"]:
    lon, lat = feature["geometry"]["coordinates"]
    place = feature["properties"]
    for entry in place["entries"]:
        name = entry["customName"] or place["name"] or place["address"]
        print(name, lat, lon, entry["note"])
```

## Reconstructing Saved

- Check `cardinalSavedPlacesVersion` before interpreting Cardinal fields.
  Each feature ID identifies a stored place. Its center and details stand on
  their own even if the ID can no longer be resolved. Null means unknown or unset.
- Build the list tree from `lists` using `parentId`. Preserve empty lists.
  Each entry belongs to the list given by `listId`. Null refers to the top
  level in both cases. A place can appear once in each list and once at the
  top level.
- At each level, show lists first, then entries. Sort each group by increasing
  `position`, which can be negative or have gaps. List and entry IDs are
  separate identifiers local to the export. Preserve their relationships
  when assigning new IDs.
- Keep every entry's own settings and annotations. `savedAt` belongs to a
  copy. `updatedAt` and `accessedAt` belong to the shared local place record.
  All times are UTC. Access times do not imply visits.

Cardinal has no import screen yet. The [round-trip test](../flutter/cardinal/test/store/saved_export_test.dart)
loads the example into a fresh database and compares the export with the original.
