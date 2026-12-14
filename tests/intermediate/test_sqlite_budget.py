import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]/'scripts'))
import sqlite_budget


class BudgetTests(unittest.TestCase):
    def test_validation(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(sqlite_budget.settings(), (8, 16, 64))
            for value in ['', '0', '-1', '1.5', ' 4', '+4', '2097152', '9'*30]:
                with patch.dict(os.environ, {'DISCORD_MIGRATION_SQLITE_CACHE_MIB': value}):
                    with self.assertRaises(ValueError):
                        sqlite_budget.settings()
            with patch.dict(os.environ, {'DISCORD_MIGRATION_SQLITE_CACHE_MIB': '32'}):
                with self.assertRaises(ValueError):
                    sqlite_budget.settings()

    def test_actual_connection_uses_configured_budget(self):
        env = dict(os.environ, DISCORD_MIGRATION_SQLITE_CACHE_MIB='4',
                   DISCORD_MIGRATION_SQLITE_SOFT_LIMIT_MIB='32', DISCORD_MIGRATION_SQLITE_HARD_LIMIT_MIB='128')
        result = subprocess.check_output([sys.executable, '-c',
            "import sqlite3,sqlite_budget,json; db=sqlite3.connect(':memory:'); sqlite_budget.apply(db); print(json.dumps([db.execute('PRAGMA '+name).fetchone()[0] for name in ['cache_size','soft_heap_limit','hard_heap_limit']]))"],
            cwd=Path(__file__).resolve().parents[2]/'scripts', env=env, text=True)
        self.assertEqual(json.loads(result), [-4096, 33554432, 134217728])
