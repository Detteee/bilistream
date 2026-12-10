import json
import unittest

import build


class PackageTests(unittest.TestCase):
    def test_reviewed_content_and_stable_ids_remain_in_the_optional_package(self):
        members = build.members()
        manifest = json.loads(members["manifest.json"])
        source = json.loads(members["source.json"])
        profiles = [json.loads(members[member["path"]]) for member in manifest["profiles"]]
        self.assertEqual(manifest["id"], "bluedafeiyu.characters")
        self.assertEqual(len(profiles), 24)
        self.assertEqual({profile["id"] for profile in profiles}, {mapping["character_id"] for mapping in source["character_mappings"]})
        self.assertFalse({"other", "owner-picks", "git"} & {profile["id"] for profile in profiles})
        selected = next(profile for profile in profiles if profile["id"] == "gemini.cat")
        self.assertIn("哈基米", selected["context_aliases"])
        self.assertNotIn("猫", selected["aliases"])
        self.assertTrue(all(variant["reference"] is None for profile in profiles for variant in profile["variants"]))
        for member in [manifest["source"], *manifest["profiles"], *manifest["files"]]:
            self.assertEqual(build.digest(members[member["path"]]), member["sha256"])
        self.assertEqual(members, build.members())


if __name__ == "__main__":
    unittest.main()
