"""Exercise installed-path selection without registration or RPCs."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class MetaInstall(unittest.TestCase):
    def test_lane_is_selected_before_fetch(self):
        source = Path(__file__).resolve().parent
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            pilot = home / ".local/share/fc-r25/meta3"
            pilot.mkdir(parents=True)
            for module in (
                "catalog_active",
                "catalog_job",
                "catalog_listener",
                "meta_source",
            ):
                shutil.copyfile(source / (module + ".py"), pilot / (module + ".py"))
            subprocess.run(
                [
                    sys.executable,
                    "-B",
                    "-s",
                    "-c",
                    """
import catalog_listener as listener, catalog_job as job
from test_catalog_listener import task, WORKFLOW
from pathlib import Path
assert listener.worker.HERE == Path.cwd()
assert listener.STATE == job.STATE == Path.home()/'.local/state/terraphim-meta-shadow'
assert job.PROJECT == 'meta' and job.INVENTORY['tests'] == 28
assert listener.REVISION == job.REVISION == '5df7fa2afa5a3f370306b13a39989ac1f032a87c'
workflow = WORKFLOW.replace('Catalog','Meta').replace('catalog','meta')
ctx = dict(repository='terraphim/meta-skill',ref='refs/heads/task/meta-fc-shadow',
    workflow='meta-shadow.yml',sha=job.REVISION,event={'after':job.REVISION})
run,sha,tid = listener.authorize(task(workflow,**ctx))
cmd = listener.worker._command(dict(run=run,sha=sha,task=tid),'a'*32)
assert '--unit=terraphim-meta-shadow-'+run+'.service' in cmd
assert '--working-directory='+str(Path.cwd()) in cmd
for invalid in (task(),task(WORKFLOW,**ctx),task(workflow,**(ctx|{'ref':'refs/heads/main'})),
                task(workflow,**(ctx|{'repository':'terraphim/grok-build-model-catalog'}))):
    try: listener.authorize(invalid)
    except ValueError: continue
    raise AssertionError('accepted assignment outside Meta pilot')
""",
                ],
                cwd=pilot,
                check=True,
                timeout=15,
                env=dict(
                    HOME=str(home), PATH="/usr/bin", PYTHONPATH=str(source), LC_ALL="C"
                ),
            )
