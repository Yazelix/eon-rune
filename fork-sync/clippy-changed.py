"""Fail on any Clippy diagnostic whose primary location is a line the candidate changes vs upstream."""
import os
import re
import subprocess
import sys

upstream, log = sys.argv[1:]
diff = subprocess.run(['git', '-C', os.environ['RUNE_SYNC_CANDIDATE'], 'diff', '--no-ext-diff', '--find-renames',
                       '-U0', upstream, os.environ['RUNE_SYNC_TREE'], '--'],
                      capture_output=True, text=True, check=True).stdout
changed, path = set(), None
for line in diff.splitlines():
    if line.startswith('+++ '):
        path = line[6:] if line.startswith('+++ b/') else None
    hunk = re.match(r'@@ -\S+ \+(\d+)(?:,(\d+))? @@', line)
    if hunk and path:
        start = int(hunk[1])
        changed.update((path, n) for n in range(start, start + int(hunk[2] or 1)))
header = re.compile(r'^(warning|error)(\[\S+\])?: (.*)$')
location = re.compile(r'^\s*--> (\S+?):(\d+):\d+')
hits, total, current = set(), 0, None
for line in open(log, errors='replace'):
    if found := header.match(line):
        current = found[1] + ': ' + found[3]
    elif (found := location.match(line)) and current:
        total += 1
        where = (os.path.normpath(found[1]), int(found[2]))
        if where in changed:
            hits.add((*where, current))
        current = None
print('clippy diagnostics:', total, 'on lines changed vs', upstream + ':', len(hits))
for path, number, message in sorted(hits):
    print(f'{path}:{number}: {message}')
sys.exit(1 if hits else 0)
