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

    def test_mixed_sums_missing_posts_but_not_distinct_hashes(self):
        source = fixture()
        source["packs"][1]["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 0}
        snapshot = manifest_stats(source)
        self.assertEqual(snapshot[1][1:3], (None, 0))
        self.assertEqual(snapshot[2][0][1][1:3], (1, 0))
        row = render(snapshot).split('<tbody class="cache-total">')[1].split("</tbody>")[0]
        self.assertEqual(row.count("Not published"), 1)

    def test_complete_site_media_counts_are_additive_but_incomplete_stay_unknown(self):
        source = fixture()
        total, first = source["packs"]
        first["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 1}
        second = deepcopy(first)
        second["booru"], second["label"] = "second", "Second"
        second["files"][0]["file"] = "other.7z"
        source["packs"].append(second)
        total["files"] = first["files"] + second["files"]
        total["posts"] = 4
        del total["mediaCounts"]
        stats = manifest_stats(source)[1]
        self.assertEqual(stats[1:3], (None, 2))
        self.assertEqual(stats[5:], (2, 0, 0, 2))
        del second["mediaCounts"]
        del second["hashCounts"]
        stats = manifest_stats(source)[1]
        self.assertEqual(stats[1:3], (None, None))
        self.assertEqual(stats[5:], (None, None, None, None))

    def test_everything_is_first_and_uses_published_global_distinct(self):
        source = fixture()
        total, first = source["packs"]
        first["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 1}
        second = deepcopy(first)
        second["booru"], second["label"] = "second", "Second site"
        second["files"][0]["file"] = "other.7z"
        source["packs"].append(second)
        total["files"] = first["files"] + second["files"]
        total["posts"] = 4
        total["mediaCounts"] = {key: value * 2 for key, value in first["mediaCounts"].items()}
        total["hashCounts"] = {"uniqueFiles": 1, "postsWithoutMd5": 2}
        page = render(manifest_stats(source))
        self.assertLess(page.index('class="cache-total"'), page.index('id="cache-sites"'))
        row = page.split('<tbody class="cache-total">')[1].split("</tbody>")[0]
        self.assertIn('>Everything</th>', row)
        self.assertIn('<td data-sort="4">4</td><td data-sort="1">1</td><td data-sort="2">2</td>', row)

    def test_invalid_aggregate_and_missing_snapshot(self):
        source = fixture()
        source["packs"][0]["files"][0]["bytes"] += 1
        with self.assertRaises(ValueError):
            manifest_stats(source)
        self.assertIn("Cache statistics unavailable", render(None))
        self.assertNotIn("Cached posts", render(None))


if __name__ == "__main__":
    unittest.main()
