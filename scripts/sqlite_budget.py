"""Shared runtime budget for Python SQLite connections; not a process RSS limit."""
import os
import re


def settings():
    values = []
    for name, default in [('CACHE', 8), ('SOFT_LIMIT', 16), ('HARD_LIMIT', 64)]:
        key = f'DISCORD_MIGRATION_SQLITE_{name}_MIB'
        value = os.environ.get(key, str(default))
        if not re.fullmatch('[0-9]+', value) or len(value) > 20 or not 1 <= int(value) <= 2097151:
            raise ValueError(f'{key} must be an integer between 1 and 2097151 MiB')
        values.append(int(value))
    cache, soft, hard = values
    if not cache <= soft <= hard:
        raise ValueError('SQLite budgets require CACHE <= SOFT_LIMIT <= HARD_LIMIT')
    return cache, soft, hard


def apply(db):
    cache, soft, hard = settings()
    db.executescript(f'PRAGMA cache_size=-{cache*1024}; PRAGMA temp_store=FILE; '
                    f'PRAGMA mmap_size=0; PRAGMA soft_heap_limit={soft*1024*1024}; '
                    f'PRAGMA hard_heap_limit={hard*1024*1024};')
