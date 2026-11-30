"""Fit a small feature-only ranker on real candidate contrasts; select using new validation only."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import sys
import time
import numpy as np
import torch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'python'))
from cnime_train.evidence_ranker import EvidenceFeatures,build_ranker,select_candidate


def rows(path): return [json.loads(line) for line in path.read_text(encoding='utf-8-sig').splitlines() if line.strip()]
def sha(path):
    with path.open('rb') as source: return hashlib.file_digest(source,'sha256').hexdigest()


def evaluate(cases,predictions,features,score_rows,margin):
    counts=Counter(); details=[]
    for source in cases:
        identity,target,raw=source['case_id'],source['target'],source['raw_pinyin']
        primary=predictions[identity].get('primary',[])
        baseline=primary[0]['text'] if primary else ''
        base_rank=next((i+1 for i,row in enumerate(primary) if row['text']==target and row['consumed_input_bytes']==len(raw)),0)
        chosen=baseline; rank=base_rank; changed=False
        if identity in features:
            case,_,eligible,direct=features[identity]
            selected=select_candidate(score_rows[identity],case['baseline_index'],eligible,direct,margin)
            if selected>=0:
                chosen=case['candidates'][selected]['text']; changed=chosen!=baseline
                if changed:
                    ordered=[chosen]+[row['text'] for row in primary if row['text']!=chosen and row['consumed_input_bytes']==len(raw)][:2]
                    rank=ordered.index(target)+1 if target in ordered else 0
        counts['cases']+=1; counts['baseline_top1']+=int(base_rank==1); counts['top1']+=int(rank==1)
        counts['top3']+=int(0<rank<=3); counts['improved']+=int(base_rank!=1 and rank==1)
        counts['harmed']+=int(base_rank==1 and rank!=1); counts['accepted']+=int(changed)
        details.append(dict(case_id=identity,target=target,baseline=baseline,selected=chosen,rank=rank,changed=changed))
    counts['net_gain_fraction']=(counts['improved']-counts['harmed'])/counts['cases']
    counts['harm_fraction']=counts['harmed']/max(1,counts['baseline_top1'])
    return dict(counts),details


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--training',type=Path,action='append',required=True)
    parser.add_argument('--validation',type=Path,required=True)
    for flag in ('character','reverse','classes','lexical','recipe','out'):
        parser.add_argument('--'+flag,type=Path,required=True)
    args=parser.parse_args(); args.out.mkdir(parents=True,exist_ok=False)
    recipe=json.loads(args.recipe.read_text()); torch.set_num_threads(2)
    encoder=EvidenceFeatures(args.character,args.reverse,args.classes,args.lexical)
    train={}; audit=Counter()
    validation_sources=[row for row in rows(args.validation/'cases.jsonl') if row['split']=='validation']
    forbidden={row['case_id'] for row in validation_sources}
    for root in args.training:
        for case in rows(root/'training.jsonl'):
            if case['case_id'] in forbidden: raise ValueError('training and new validation identities overlap')
            if case['case_id'] in train: raise ValueError('duplicate training identity')
            x,eligible,direct=encoder.encode(case)
            target=next(i for i,row in enumerate(case['candidates']) if row['stable_id']==case['target_stable_id'])
            if case['baseline_index']<0 or direct or not eligible[target] or not eligible[case['baseline_index']]:
                audit['not_actionable']+=1; continue
            train[case['case_id']]=(case,x,eligible,direct,target); audit['trainable']+=1
    validation={}
    for case in rows(args.validation/'training.jsonl'):
        if case['split']!='validation': continue
        x,eligible,direct=encoder.encode(case)
        validation[case['case_id']]=(case,x,eligible,direct)
    encoder.close()
    if not train: raise ValueError('no actionable training examples')
    concatenated=np.concatenate([item[1] for item in train.values()])
    mean=concatenated.mean(0); scale=np.maximum(concatenated.std(0),0.1)
    np.savez(args.out/'normalization.npz',mean=mean,scale=scale)
    (args.out/'features.json').write_text(json.dumps(encoder.names),encoding='utf-8')
    prepared=[(torch.from_numpy((x-mean)/scale),torch.from_numpy(eligible),target,case['baseline_index']) for case,x,eligible,_,target in train.values()]
    validation_tensors={identity:torch.from_numpy((row[1]-mean)/scale) for identity,row in validation.items()}
    predictions={row['case_id']:row for row in rows(args.validation/'predictions.jsonl')}
    trials=[]; best=None; started=time.monotonic()
    for hidden in recipe['hidden_sizes']:
        torch.manual_seed(recipe['seed']); rng=np.random.default_rng(recipe['seed'])
        model=build_ranker(len(mean),hidden)
        optimizer=torch.optim.AdamW(model.parameters(),lr=recipe['learning_rate'],weight_decay=recipe['weight_decay'])
        for epoch in range(recipe['epochs']):
            model.train()
            order=rng.permutation(len(prepared))
            for start in range(0,len(order),32):
                batch=[prepared[i] for i in order[start:start+32]]
                width=max(len(row[0]) for row in batch)
                x=torch.zeros((len(batch),width,len(mean))); mask=torch.zeros((len(batch),width),dtype=torch.bool)
                targets=[]; baselines=[]
                for index,(values,eligible,target,baseline) in enumerate(batch):
                    x[index,:len(values)]=values; mask[index,:len(values)]=eligible
                    targets.append(target); baselines.append(baseline)
                scores=model(x).squeeze(-1).masked_fill(~mask,-1e4)
                target_tensor=torch.tensor(targets)
                loss=torch.nn.functional.cross_entropy(scores,target_tensor)
                protected=target_tensor==torch.tensor(baselines)
                if protected.any():
                    base=scores[protected].gather(1,target_tensor[protected,None]).squeeze(1)
                    other=scores[protected].clone(); other.scatter_(1,target_tensor[protected,None],-1e4)
                    loss=loss+recipe['preservation_weight']*torch.relu(other.max(1).values-base+0.5).mean()
                optimizer.zero_grad(); loss.backward(); torch.nn.utils.clip_grad_norm_(model.parameters(),5); optimizer.step()
            if (epoch+1)%10: continue
            model.eval()
            with torch.no_grad(): scored={identity:model(x).squeeze(-1).numpy() for identity,x in validation_tensors.items()}
            for margin in recipe['margin_grid']:
                metrics,details=evaluate(validation_sources,predictions,validation,scored,margin)
                trial=dict(hidden=hidden,epoch=epoch+1,margin=margin,**metrics); trials.append(trial)
                if metrics['harm_fraction']>recipe['maximum_harm_fraction']: continue
                priority=(metrics['improved']-metrics['harmed'],-metrics['harmed'],-metrics['accepted'],-hidden,-epoch)
                if best is None or priority>best[0]:
                    best=(priority,trial,details)
                    torch.save(model.state_dict(),args.out/'best.pt')
            print(json.dumps({'hidden':hidden,'epoch':epoch+1,'best':best[1] if best else None,'seconds':time.monotonic()-started}),flush=True)
    if best is None: raise ValueError('no candidate model satisfied validation harm bound')
    report={'schema':'cnime-evidence-ranker-validation-v6','selected':best[1],
            'validation_passed':best[1]['net_gain_fraction']>=recipe['minimum_net_gain_fraction'],
            'training_audit':dict(audit),'training_sources':[{'path':str(root),'sha256':sha(root/'training.jsonl')} for root in args.training],
            'validation_manifest_sha256':sha(args.validation/'manifest.json'),'recipe_sha256':sha(args.recipe),
            'model_sha256':sha(args.out/'best.pt'),'trials':trials,'cases':best[2],
            'test_used_for_selection':False,'reported_cases_used_for_training':False,'runtime_enabled':False}
    (args.out/'report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
    print(json.dumps({key:value for key,value in report.items() if key not in ('cases','trials')},ensure_ascii=False),flush=True)
    return 0 if report['validation_passed'] else 1


if __name__=='__main__': raise SystemExit(main())
