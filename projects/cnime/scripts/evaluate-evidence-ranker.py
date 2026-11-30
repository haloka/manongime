"""Evaluate an already frozen evidence ranker without changing weights, threshold, or candidate pool."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import numpy as np
import torch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'python'))
from cnime_train.evidence_ranker import EvidenceFeatures,build_ranker
from cnime_train.runtime_dataset import observed_case,attach_primary_baseline
spec=importlib.util.spec_from_file_location('evidence_training',Path(__file__).with_name('train-evidence-ranker.py'))
training=importlib.util.module_from_spec(spec); spec.loader.exec_module(training)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for flag in ('replay','model','character','reverse','classes','lexical','recipe','out'):
        parser.add_argument('--'+flag,type=Path,required=True)
    parser.add_argument('--diagnostic-cases',type=Path)
    args=parser.parse_args()
    report=json.loads((args.model/'report.json').read_text(encoding='utf-8'))
    recipe=json.loads(args.recipe.read_text())
    if not report['validation_passed'] or training.sha(args.recipe)!=report['recipe_sha256'] or training.sha(args.model/'best.pt')!=report['model_sha256']:
        raise ValueError('frozen model or recipe identity mismatch')
    predictions={row['case_id']:row for row in training.rows(args.replay/'predictions.jsonl')}
    if args.diagnostic_cases:
        sources=training.rows(args.diagnostic_cases); records={}; requests={}; audit=[]
        for line in (args.replay/'host.stdout.log').open(encoding='utf-8'):
            if line.startswith('{"'):
                row=json.loads(line)
                if row.get('schema')=='cnime-runtime-training-paths-v1': records[(row['context_id'],row['raw_pinyin'])]=row
        for index,source in enumerate(sources,1):
            case,status=observed_case({**source,'split':'diagnostic','source_group':'diagnostic','source_class':'local-private'},records.get((index,source['raw_pinyin'])))
            audit.append(status)
            if case:
                attach_primary_baseline(case,predictions[source['case_id']]); requests[case['case_id']]=case
    else:
        sources=[row for row in training.rows(args.replay/'cases.jsonl') if row['split']=='test']
        requests={row['case_id']:row for row in training.rows(args.replay/'training.jsonl') if row['split']=='test'}
        audit=training.rows(args.replay/'audit.jsonl')
    if any(source['case_id'] not in predictions for source in sources): raise ValueError('incomplete evaluation')
    with np.load(args.model/'normalization.npz') as arrays: mean,scale=arrays['mean'],arrays['scale']
    model=build_ranker(len(mean),report['selected']['hidden'])
    model.load_state_dict(torch.load(args.model/'best.pt',map_location='cpu',weights_only=True)); model.eval(); torch.set_num_threads(2)
    encoder=EvidenceFeatures(args.character,args.reverse,args.classes,args.lexical)
    features={}; scored={}
    with torch.no_grad():
        for identity,case in requests.items():
            x,eligible,direct=encoder.encode(case)
            features[identity]=(case,x,eligible,direct)
            scored[identity]=model(torch.from_numpy((x-mean)/scale)).squeeze(-1).numpy()
    encoder.close()
    metrics,details=training.evaluate(sources,predictions,features,scored,report['selected']['margin'])
    passed=metrics['net_gain_fraction']>=recipe['minimum_net_gain_fraction'] and metrics['harm_fraction']<=recipe['maximum_harm_fraction']
    output={'schema':'cnime-evidence-ranker-confirmation-v6','metrics':metrics,'passed':passed,
            'selection_sha256':training.sha(args.model/'report.json'),'parameters_changed':False,
            'runtime_enabled':False,'cases':details,'recall_audit':audit}
    if args.diagnostic_cases:
        output['diagnostic_cases_passed']=sum(0<row['rank']<=source.get('maximum_rank',3) for row,source in zip(details,sources))
        output['passed']=output['diagnostic_cases_passed']==len(sources)
    args.out.mkdir(parents=True,exist_ok=False)
    (args.out/'report.json').write_text(json.dumps(output,ensure_ascii=False,indent=2),encoding='utf-8')
    print(json.dumps({key:value for key,value in output.items() if key not in ('cases','recall_audit')},ensure_ascii=False),flush=True)
    return 0 if output['passed'] else 1


if __name__=='__main__': raise SystemExit(main())
