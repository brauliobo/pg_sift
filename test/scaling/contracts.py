import resource
import signal
import subprocess
import sys

resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
for contract in ('fixed', 'linear', 'disjoint', 'steps'):
    if subprocess.run([sys.argv[1], contract]).returncode != -signal.SIGABRT:
        sys.exit(f'{contract} accepted work beyond its bound')
    subprocess.run([sys.argv[1] + '-release', contract], check=True)
print('scaling: release erasure and four over-budget checks passed')
