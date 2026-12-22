"""Run with python3 -m unittest discover -s docs/site."""
from copy import deepcopy
import unittest

from cache_page import manifest_stats, render


def fixture():
    site = {
        "booru": "test", "label": "A <test> site", "posts": 2,
        "mediaCounts": {"images": 1, "videos": 0, "gifs": 0, "unknown": 1},
        "fill": ["Never render this"], "files": [{"file": "shard.7z", "bytes": 1000, "posts": 2}],
    }
    return {"format": "stashddl-booru-cache", "version": 2, "exported": 1797546042,
            "packs": [dict(deepcopy(site), booru=None), site]}


class CachePageTests(unittest.TestCase):
    def test_legacy_shows_missing_not_zero_and_escapes_labels(self):
        page = render(manifest_stats(fixture()))
        self.assertIn("Not published", page)
        self.assertIn('data-sort="0">0', page)
        self.assertIn("A &lt;test&gt; site", page)
        self.assertNotIn("shard.7z", page)
        self.assertNotIn("Never render this", page)

    def test_exact_hash_counts(self):
        source = fixture()
        for pack in source["packs"]:
            pack["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 0}
        snapshot = manifest_stats(source)
        self.assertEqual(snapshot[1][1:3], (1, 0))
        self.assertNotIn("Not published", render(snapshot))

    def test_mixed_does_not_infer_global_hash_totals(self):
        source = fixture()
        source["packs"][1]["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 0}
        snapshot = manifest_stats(source)
        self.assertEqual(snapshot[1][1:3], (None, None))
        self.assertEqual(snapshot[2][0][1][1:3], (1, 0))

    def test_invalid_aggregate_and_missing_snapshot(self):
        source = fixture()
        source["packs"][0]["files"][0]["bytes"] += 1
        with self.assertRaises(ValueError):
            manifest_stats(source)
        self.assertIn("Cache statistics unavailable", render(None))
        self.assertNotIn("Cached posts", render(None))


if __name__ == "__main__":
    unittest.main()
