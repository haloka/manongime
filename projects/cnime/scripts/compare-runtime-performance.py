"""Compare exact selectable output and latency on fixed cases in private Host endpoints."""
import argparse
import importlib.util
import json
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location('ranking_lab', Path(__file__).with_name('run-ranking-lab.py'))
lab = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = lab
spec.loader.exec_module(lab)

def quantile(values, fraction):
    values = sorted(values)
    return values[int((len(values) - 1) * fraction)] if values else None

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('before-host', 'before-engine', 'after-host', 'after-engine', 'cases', 'out'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--incremental', action='store_true')
    parser.add_argument('--after-first', action='store_true')
    args = parser.parse_args()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    cases_path = args.cases.resolve()
    cases = lab.read_rows(cases_path)
    if not cases or len({case['case_id'] for case in cases}) != len(cases):
        raise ValueError('performance comparison requires nonempty, uniquely identified cases')
    probe = lab.ROOT / 'target/release/cnime-decode-ipc-probe.exe'
    files = [cases_path, probe, args.before_host.resolve(), args.before_engine.resolve(), args.after_host.resolve(), args.after_engine.resolve()]
    identities = {str(p):lab.digest(p) for p in files}
    lab.write_json(args.out / 'identities.json', identities)
    observations, measurements = {}, {}
    for label in (('after', 'before') if args.after_first else ('before', 'after')):
        print('replay=' + label, flush=True)
        observations[label], measurements[label] = lab.replay(cases_path, args.out / label,
            getattr(args, label + '_host').resolve(), probe, getattr(args, label + '_engine').resolve(),
            1800, incremental=args.incremental, context_preview=False)
    differences = []
    metrics = {}
    for label, rows in observations.items():
        times = [r['engine_elapsed_us'] for r in rows.values() if r.get('engine_elapsed_us') is not None]
        metrics[label] = {
            'observed':len(rows), 'p50_us':quantile(times,.5), 'p95_us':quantile(times,.95), 'p99_us':quantile(times,.99),
            'final_over_45ms':sum(r.get('deadline_exceeded') is True for r in rows.values()),
            'cases_with_late_steps':sum(r.get('incremental_deadline_steps',0)>0 for r in rows.values()),
            'top1':sum(lab.full_rank(rows.get(c['case_id'],{}).get('primary',[]),c['target'],c['raw_pinyin'])==1 for c in cases),
            'top3':sum((lab.full_rank(rows.get(c['case_id'],{}).get('primary',[]),c['target'],c['raw_pinyin']) or 999)<=3 for c in cases),
        }
    for case in cases:
        before = observations['before'].get(case['case_id'])
        after = observations['after'].get(case['case_id'])
        if before is None or after is None:
            differences.append({'case_id':case['case_id'],'error':'missing observation'})
            continue
        changed = [key for key in ('status','resolution','primary','reranked') if before.get(key)!=after.get(key)]
        if changed:
            differences.append({'case_id':case['case_id'],'raw_pinyin':case['raw_pinyin'],'changed':changed,
                'before':{k:before.get(k) for k in changed},'after':{k:after.get(k) for k in changed}})
    assert all(lab.digest(Path(p))==h for p,h in identities.items()), 'inputs changed during replay'
    passed = all(m['complete'] for m in measurements.values()) and not differences
    result = {'schema':'cnime-runtime-equivalence-performance-v1','status':'passed' if passed else 'failed',
        'case_count':len(cases),'incremental':args.incremental,'after_first':args.after_first,
        'changed_cases':len(differences),'metrics':metrics,'measurements':measurements,
        'scope':'Two fresh private hosts on identical frozen inputs; empty learning stores; no learning feedback. Latency is measured, not predicted from microbenchmarks.',
        'system_installation_modified':False}
    lab.write_rows(args.out / 'differences.jsonl', differences)
    lab.write_json(args.out / 'result.json', result)
    print(json.dumps(result,ensure_ascii=False),flush=True)
    raise SystemExit(0 if passed else 1)

if __name__ == '__main__': main()
