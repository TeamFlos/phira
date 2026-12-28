import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = Path("scripts/add_locale_lang.sh")
LIB = Path("prpr-l10n/src/lib.rs")


class AddLocaleTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.lib = self.root / LIB
        self.lib.parent.mkdir(parents=True)
        (self.root / SCRIPT).parent.mkdir()
        shutil.copy(ROOT / SCRIPT, self.root / SCRIPT)
        for project in ("phira", "prpr"):
            source = self.root / project / "locales/en-US"
            source.mkdir(parents=True)
            (source / "example.ftl").touch()

    def add(self, tag, name):
        subprocess.run(["bash", SCRIPT, tag, name], cwd=self.root, check=True, stdout=subprocess.DEVNULL)

    def test_checked_in_order(self):
        # A new entry must not reorder any of the checked-in names.
        original = (ROOT / LIB).read_text(encoding="utf-8")
        self.lib.write_text(original, encoding="utf-8")
        self.add("xx-XX", "Example")
        updated = self.lib.read_text(encoding="utf-8")
        entry = '    "xx-XX": "Example",\n'
        self.assertIn(entry, updated)
        self.assertEqual(updated.replace(entry, ""), original)

    def test_display_names_and_scripts(self):
        self.lib.write_text('langs! {\n    "en-US": "English"\n}\n', encoding="utf-8")
        for tag, name in [
            ("ja-JP", "日本語"),
            ("ru-RU", "Русский"),
            ("pl-PL", "Polski"),
            ("tr-TR", "Türkçe"),
            ("fi-FI", "Suomi"),
            ("cs-CZ", "Čeština"),
        ]:
            self.add(tag, name)
        self.assertEqual(
            self.lib.read_text(encoding="utf-8"),
            """langs! {
    "cs-CZ": "Čeština",
    "en-US": "English",
    "pl-PL": "Polski",
    "fi-FI": "Suomi",
    "tr-TR": "Türkçe",
    "ru-RU": "Русский",
    "ja-JP": "日本語"
}
""",
        )
        for project in ("phira", "prpr"):
            self.assertTrue((self.root / project / "locales/cs-CZ/example.ftl").is_file())


if __name__ == "__main__":
    unittest.main()
