"""Train bounded word associations from a frozen corpus; do not memorize reported sentences."""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
import time
import numpy as np

spec=importlib.util.spec_from_file_location('freeze',Path(__file__).with_name('prepare-language-ranking-experiment.py'))
freeze=importlib.util.module_from_spec(spec);spec.loader.exec_module(freeze)

def lower_bound(k,n):
    z=1.96;p=k/n;z2=z*z
    return max(0,(p+z2/(2*n)-z*math.sqrt(p*(1-p)/n+z2/(4*n*n)))/(1+z2/n))

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ('freeze','confirmation','lexical','classes','syntax','out'):parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--exclude',type=Path,action='append',default=[])
    args=parser.parse_args();args.out.mkdir(parents=True,exist_ok=False)
    started=time.monotonic();manifest=json.loads((args.freeze/'manifest.json').read_text(encoding='utf-8'))
    package=json.loads(args.syntax.read_text(encoding='utf-8'))
    if package['source_class_sha256']!=freeze.digest_file(args.classes/'training-report.json'):raise ValueError('class model mismatch')
    tags=json.loads((args.classes/'tags.json').read_text(encoding='utf-8'))
    word_tags={word:tags[tag] for word,_,tag in package['tokenizer']}
    lexical_report=json.loads((args.lexical/'training-report.json').read_text(encoding='utf-8'))
    if package['source_lexical_sha256']!=freeze.digest_file(args.lexical/'training-report.json'):raise ValueError('lexical model mismatch')
    if lexical_report['word_table_sha256']!=freeze.digest_file(args.lexical/'words.json') or lexical_report['counts_sha256']!=freeze.digest_file(args.lexical/'counts.npy'):raise ValueError('lexical parameters changed')
    source_words=json.loads((args.lexical/'words.json').read_text(encoding='utf-8'));counts=np.load(args.lexical/'counts.npy').sum(1)
    words=[w for i,w in enumerate(source_words) if 2<=len(w)<=8 and counts[i]>=64 and freeze.HAN.fullmatch(w)]
    index={w:i for i,w in enumerate(words)}
    if len(words)>=65536:raise ValueError('word id bound exceeded')
    excluded=set()
    for path in (args.freeze/'inputs.jsonl',args.confirmation/'inputs.jsonl'):
        excluded.update(r['target'] for r in map(json.loads,path.read_text(encoding='utf-8-sig').splitlines()) if r['split']!='train')
    for path in [Path(e['path']) for e in manifest['excluded_files']]+args.exclude:
        excluded.update(r['target'] for r in map(json.loads,path.read_text(encoding='utf-8-sig').splitlines()))
    forbidden=re.compile('|'.join(re.escape(s) for s in sorted(excluded) if s))
    totals=[0]*len(words);pairs=Counter();audit=Counter();seen=set();digest=hashlib.sha256();window=3
    with Path(manifest['corpus']).open('rb') as source:
        for line_no,raw in enumerate(source,1):
            digest.update(raw);tokens=raw.decode('utf-8').split();text=''.join(tokens)
            split,identity=freeze.split_for(text)
            if split!='train':audit['heldout_sentence']+=1;continue
            if forbidden.search(text):audit['heldout_target_span']+=1;continue
            if identity in seen:audit['duplicate_sentence']+=1;continue
            seen.add(identity);audit['training_sentence']+=1
            ids=[index.get(t) for t in tokens]
            for pos,left in enumerate(ids):
                if left is None:continue
                totals[left]+=1
                neighbors={right for right in ids[max(0,pos-window):pos+window+1] if right is not None and right!=left}
                for right in neighbors:pairs[(left<<16)|right]+=1
            if line_no%500000==0:print(f'scanned={line_no} word_pairs={len(pairs)}',flush=True)
    if digest.hexdigest()!=manifest['corpus_sha256']:raise ValueError('corpus changed')
    total=sum(totals);by_left=defaultdict(list)
    for key,k in pairs.items():
        left,right=key>>16,key&65535
        if k<3 or totals[left]<64 or totals[right]<64:continue
        gain=math.log(max(lower_bound(k,totals[left]),1e-30)/(totals[right]/total)/(2*window))
        if gain>0:by_left[left].append((gain,k,right))
    edges=[]
    for left,values in sorted(by_left.items()):
        for _,k,right in sorted(values,key=lambda t:(-t[0],-t[1],t[2]))[:32]:edges.append([left,right,k])
    package['word_associations']={'schema':'cnime-word-association-v1','words':words,'totals':totals,'context_tokens':total,'window_tokens':window,'edges':edges}
    package['word_associations']['noun_contexts']=[i for i,w in enumerate(words) if word_tags.get(w,'').startswith('n')]
    package['word_associations']['content_words']=[i for i,w in enumerate(words) if word_tags.get(w,'')[:1] in ('n','v','a')]
    package['word_associations']['context_policy']='noun-topic-with-grammatical-backoff-v1'
    output=args.out/'quantity-syntax.json';output.write_text(json.dumps(package,ensure_ascii=False,separators=(',',':')),encoding='utf-8')
    if output.stat().st_size>32*1024*1024:raise ValueError('runtime package exceeds loader bound')
    report={'schema':'cnime-word-association-training-v1','corpus_sha256':digest.hexdigest(),'base_syntax_sha256':freeze.digest_file(args.syntax),'training_audit':dict(audit),'vocabulary':len(words),'context_tokens':total,'observed_pairs':len(pairs),'retained_edges':len(edges),'window_tokens':window,'minimum_word_observations':64,'minimum_pair_observations':3,'neighbors_per_word':32,'excluded_targets_sha256':hashlib.sha256('\n'.join(sorted(excluded)).encode()).hexdigest(),'excluded_files':[{'path':str(p),'sha256':freeze.digest_file(p)} for p in args.exclude],'model_sha256':freeze.digest_file(output),'bytes':output.stat().st_size,'seconds':time.monotonic()-started,'system_modified':False}
    (args.out/'training-report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8');print(json.dumps(report,ensure_ascii=False),flush=True)

if __name__=='__main__':main()
