"""Exercise real isolated IPC learning, restart, and cross-context protection."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import time
import uuid

HIDDEN = getattr(subprocess, 'CREATE_NO_WINDOW', 0)


def digest(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


class Host:
    def __init__(self, host, engine, probe, directory):
        self.host, self.engine, self.probe, self.directory = host, engine, probe, directory
        self.scope='learn-'+uuid.uuid4().hex
        self.directory.mkdir(parents=True,exist_ok=False)
        self.process=None; self.round=0; self.calls=0
    def start(self):
        self.round+=1
        self.stdout=self.directory/f'host-{self.round}.stdout.log'; self.stderr=self.directory/f'host-{self.round}.stderr.log'
        with self.stdout.open('xb') as out, self.stderr.open('xb') as err:
            self.process=subprocess.Popen([str(self.host),'--persistent','true','--test-endpoint-scope',self.scope,
                '--engine-current',str(self.engine),'--user-data-store',str(self.directory/'user.dpapi'),
                '--accept-timeout-ms','20000','--io-timeout-ms','1500'],stdout=out,stderr=err,creationflags=HIDDEN)
        for _ in range(300):
            if self.process.poll() is not None:raise RuntimeError('isolated learning host exited')
            if 'ready pipe=' in self.stdout.read_text('utf-8',errors='replace'):return
            time.sleep(.05)
        raise TimeoutError('isolated learning host did not become ready')
    def stop(self):
        if self.process is None:return
        try:
            subprocess.run([str(self.host),'--shutdown-existing','true','--test-endpoint-scope',self.scope,
                '--accept-timeout-ms','3000','--io-timeout-ms','1500'],capture_output=True,timeout=8,creationflags=HIDDEN)
            self.process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            self.process.kill();self.process.wait()
        self.process=None
    def call(self, raw, context, expected, learn=None, after=None):
        self.calls+=1
        args=[str(self.probe),'--test-endpoint-scope',self.scope,'--allow-late','true','--pinyin',raw,
              '--left-context',context,'--expected-candidate',expected,'--io-timeout-ms','1500','--result-timeout-ms','2000']
        if learn:args+=['--learn-candidate',learn]
        if after:args+=['--expected-after-learning',after]
        result=subprocess.run(args,capture_output=True,timeout=40,creationflags=HIDDEN)
        (self.directory/f'probe-{self.calls}.stdout.json').write_bytes(result.stdout)
        (self.directory/f'probe-{self.calls}.stderr.log').write_bytes(result.stderr)
        if result.returncode:raise RuntimeError(result.stderr.decode('utf-8',errors='replace'))
        return json.loads(result.stdout)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for name in ('host','engine','probe','cases','out'):p.add_argument('--'+name,type=Path,required=True)
    a=p.parse_args();a.host=a.host.resolve();a.engine=a.engine.resolve();a.probe=a.probe.resolve();a.out=a.out.resolve()
    a.out.mkdir(parents=True,exist_ok=False)
    cases={r['case_id']:r for r in map(json.loads,a.cases.read_text('utf-8').splitlines())}
    pairs=[('context-02-a','context-02-b'),('context-03-a','context-03-b'),('context-04-b','context-04-a'),
           ('context-06-b','context-06-a'),('context-08-a','context-08-b'),('context-09-b','context-09-a'),
           ('context-10-b','context-10-a'),('context-11-b','context-11-a'),('context-12-b','context-12-a')]
    rows=[]
    for name,contrast_name in pairs:
        c,other=cases[name],cases[contrast_name]
        h=Host(a.host,a.engine,a.probe,a.out/name)
        try:
            h.start(); before=h.call(c['raw_pinyin'],c['context'],c['target']); contrast=h.call(other['raw_pinyin'],other['context'],other['target'])
            taught=before['primary_top_candidate']!=c['target']
            after=h.call(c['raw_pinyin'],c['context'],c['target'],c['target']) if taught else before
            actual=after['personalized_top_candidate'] if taught else after['primary_top_candidate']
            if actual!=c['target']:raise AssertionError('contextual choice did not take effect')
            protected=h.call(other['raw_pinyin'],other['context'],other['target'])
            if protected['primary_top_candidate']!=contrast['primary_top_candidate']:raise AssertionError('learning leaked into contrast context')
            h.stop();h.start();restart=h.call(c['raw_pinyin'],c['context'],c['target'])
            if restart['primary_top_candidate']!=c['target']:raise AssertionError('learned preference did not survive restart')
            rows.append({'case_id':name,'target':c['target'],'before':before['primary_top_candidate'],'taught':taught,
                         'after':actual,'contrast_before':contrast['primary_top_candidate'],'contrast_after':protected['primary_top_candidate'],
                         'restart':restart['primary_top_candidate'],'passed':True})
            print(json.dumps(rows[-1],ensure_ascii=False),flush=True)
        finally:h.stop()
    h=Host(a.host,a.engine,a.probe,a.out/'global-repetition')
    try:
        h.start(); initial=h.call('buji','','不急'); target='不急'
        if initial['primary_top_candidate']==target:
            target=next(c['text'] for c in initial['primary_candidates'] if c['text']!=target and c['consumed_input_bytes']==4)
        first=h.call('buji','',target,target,initial['primary_top_candidate'])
        second=h.call('buji','',target,target,target)
        h.stop();h.start();restart=h.call('buji','',target)
        if restart['primary_top_candidate']!=target:raise AssertionError('global preference did not persist')
        global_result={'before':initial['primary_top_candidate'],'chosen':target,'after_one':first['personalized_top_candidate'],
                       'after_two':second['personalized_top_candidate'],'restart':restart['primary_top_candidate'],'passed':True}
    finally:h.stop()
    result={'schema':'cnime-primary-learning-contract-v1','status':'passed','cases':rows,'global_repetition':global_result,
            'host_sha256':digest(a.host),'engine_manifest_sha256':digest(a.engine),'probe_sha256':digest(a.probe),
            'cases_sha256':digest(a.cases),'latency_policy':'ReportOnly','real_user_store_used':False,'scope':'Functional learning contracts, not independent semantic accuracy.'}
    (a.out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),'utf-8')


if __name__=='__main__':main()
