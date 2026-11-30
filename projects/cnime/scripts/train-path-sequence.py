"""Train bounded conditional token evidence for path decisions on frozen training sentences."""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
from pathlib import Path
import re

spec=importlib.util.spec_from_file_location('freeze',Path(__file__).with_name('prepare-language-ranking-experiment.py'))
freeze=importlib.util.module_from_spec(spec);spec.loader.exec_module(freeze)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ('freeze','syntax','exclusions-report','out'):
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--exclude',type=Path,action='append',required=True)
    args=parser.parse_args();args.out.mkdir(parents=True,exist_ok=False)
    manifest=json.loads((args.freeze/'manifest.json').read_text(encoding='utf8'))
    package=json.loads(args.syntax.read_text(encoding='utf-8-sig'))
    previous=json.loads(args.exclusions_report.read_text(encoding='utf8'))
    assert previous['corpus_sha256']==manifest['corpus_sha256']
    paths={Path(r['path']) for r in previous['excluded_files']}|set(args.exclude)
    excluded=set()
    for path in paths:
        for line in path.read_text(encoding='utf-8-sig').splitlines():
            row=json.loads(line)
            if row.get('split')!='train':
                excluded.update(t for t in [row.get('target'),*row.get('forbidden_complete',[])] if t)
    groups=defaultdict(list)
    for text in sorted(excluded):
        if len(text)>=4:groups[text[0]].append(re.escape(text))
    forbidden={c:re.compile('|'.join(rows)) for c,rows in groups.items()}
    tags={w:t for w,_,t in package['tokenizer'] if freeze.HAN.fullmatch(w)}
    heads,following,tag_counts,bigrams,trigrams=Counter(),Counter(),Counter(),Counter(),Counter()
    left_totals,preceding=Counter(),Counter()
    starts,occurrences=Counter(),Counter()
    seen,audit,digest=set(),Counter(),hashlib.sha256()
    with Path(manifest['corpus']).open('rb') as stream:
        for index,raw in enumerate(stream,1):
            digest.update(raw);tokens=raw.decode('utf8').split();text=''.join(tokens)
            split,identity=freeze.split_for(text)
            if split!='train':audit['heldout_sentence']+=1;continue
            if text in excluded or any(forbidden[c].search(text) for c in set(text).intersection(forbidden)):
                audit['excluded_target_span']+=1;continue
            if identity in seen:audit['duplicate_sentence']+=1;continue
            seen.add(identity);audit['training_sentence']+=1
            seq=[tags.get(w,127) for w in tokens]
            for i,(word,tag) in enumerate(zip(tokens,seq)):
                if tag==127:continue
                occurrences[word]+=1
                if i==0:starts[word]+=1
                tag_counts[tag]+=1
                if i and seq[i-1]!=127:
                    left_totals[word]+=1;preceding[word,seq[i-1]]+=1
                if i+1<len(tokens) and seq[i+1]!=127:
                    heads[word]+=1;following[word,seq[i+1]]+=1
                    bigrams[tag,seq[i+1]]+=1
                    if i and seq[i-1]!=127:trigrams[seq[i-1],tag,seq[i+1]]+=1
            if index%500000==0:print('scanned',index,flush=True)
    assert digest.hexdigest()==manifest['corpus_sha256']
    words=sorted(w for w,n in heads.items() if n>=32 and len(w)<=8);ids={w:i for i,w in enumerate(words)}
    rows=[[] for _ in words]
    left_rows=[[] for _ in words]
    for (word,tag),n in sorted(following.items()):
        if word in ids and n>=2:rows[ids[word]].extend([tag,n])
    for (word,tag),n in sorted(preceding.items()):
        if word in ids and n>=2:left_rows[ids[word]].extend([tag,n])
    data={'schema':'cnime-path-sequence-v1','source_lexicon_sha256':package['composition_evidence']['source_lexicon_sha256'],
        'words':words,'totals':[heads[w] for w in words],'rows':rows,
        'left_totals':[left_totals[w] for w in words],'left_rows':left_rows,
        'starts':[starts[w] for w in words],'occurrences':[occurrences[w] for w in words],
        'tag_counts':[tag_counts[i] for i in range(128)],
        'bigrams':[[a*128+b,n] for (a,b),n in sorted(bigrams.items())],
        'trigrams':[[a*16384+b*128+c,n] for (a,b,c),n in sorted(trigrams.items())]}
    assert 'path_sequence' not in package
    package['path_sequence']=data
    target=args.out/'quantity-syntax.json'
    target.write_text(json.dumps(package,ensure_ascii=False,separators=(',',':')),encoding='utf8')
    assert target.stat().st_size<=64*1024*1024
    report={'schema':'cnime-path-sequence-training-v1','corpus_sha256':digest.hexdigest(),
        'base_syntax_sha256':freeze.digest_file(args.syntax),'syntax_sha256':freeze.digest_file(target),
        'trainer_sha256':freeze.digest_file(Path(__file__)),'training_audit':dict(audit),
        'profiles':len(words),'word_tag_edges':sum(len(r)//2 for r in rows),'left_tag_edges':sum(len(r)//2 for r in left_rows),'trigrams':len(trigrams),
        'bytes':target.stat().st_size,'existing_evidence_changed':False,'benchmark_labels_used_as_features':False,
        'excluded_files':[{'path':str(p.resolve()),'sha256':freeze.digest_file(p)} for p in sorted(paths)]}
    (args.out/'training-report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf8')
    print(json.dumps({k:v for k,v in report.items() if k!='excluded_files'},ensure_ascii=False))

if __name__=='__main__':main()
