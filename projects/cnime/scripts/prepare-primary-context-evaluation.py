"""Freeze independent word-in-context replay cases before decoding any candidate.

Only words with one verified dictionary reading are eligible. Sampling is sentence-disjoint
from training, with at most two cases per homophone family in each split.
"""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re


def module(name,path):
    spec=importlib.util.spec_from_file_location(name,path); m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m


freeze=module('freeze',Path(__file__).with_name('prepare-language-ranking-experiment.py'))
audit=module('audit',Path(__file__).with_name('audit-lexicon-weight-collisions.py'))


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for name in ('freeze','source-manifest','syntax','out'):p.add_argument('--'+name,type=Path,required=True)
    p.add_argument('--per-split',type=int,default=200)
    a=p.parse_args();a.out.mkdir(parents=True,exist_ok=False)
    model=json.loads(a.syntax.read_text('utf-8-sig'))['primary_context']
    vocab={w for g in model['groups'] for w in g['words']}
    readings={w:set() for w in vocab}
    source=json.loads(a.source_manifest.read_text('utf-8-sig'));layers=Path(source['source']['baseline_layers'])
    manifests=json.loads((layers/'layers-manifest.json').read_text('utf-8-sig'))
    for layer in manifests['layers']:
        path=layers/layer['path']
        if freeze.digest_file(path).upper()!=layer['sha256'].upper():raise ValueError('dictionary source changed')
        for (word,reading),_ in audit.rows(path):
            if word in readings:readings[word].add(reading)
    readings={w:next(iter(r)) for w,r in readings.items() if len(r)==1 and re.fullmatch('[a-z]+(?: [a-z]+)*',next(iter(r)))}
    corpus=json.loads((a.freeze/'manifest.json').read_text('utf-8'));groups={'validation':{},'test':{}};seen=set();digest=hashlib.sha256()
    with Path(corpus['corpus']).open('rb') as stream:
        for line,raw in enumerate(stream,1):
            digest.update(raw);tokens=raw.decode('utf-8').split();text=''.join(tokens);split,identity=freeze.split_for(text)
            identity=identity.hex()
            if split=='train' or identity in seen:continue
            seen.add(identity);options=[]
            for index,word in enumerate(tokens):
                if word not in readings or index==0:continue
                left=''.join(tokens[:index])[-64:]
                if len(left)<4:continue
                key=hashlib.sha256(('primary-context-eval-v1|'+identity+'|'+str(index)).encode()).hexdigest()
                options.append((key,word,left,readings[word],index))
            if not options:continue
            key,word,left,reading,index=min(options)
            row={'case_id':'context-source-'+key[:20],'family_id':reading,'source_sentence_sha256':identity,'source_line':line,
                 'source_token_index':index,'split':split,'context':left,'target':word,'pinyin':reading,'raw_pinyin':reading.replace(' ',''),
                 'variant':'original','source_kind':'general-corpus','label_scope':'source word after genuine preceding context; vocabulary known, source sentence held out'}
            family=groups[split].setdefault(reading,[]);family.append((key,row));family.sort(key=lambda r:r[0]);del family[2:]
    if digest.hexdigest()!=corpus['corpus_sha256']:raise ValueError('corpus changed')
    outputs={};counts={}
    for split,families in groups.items():
        rows=[r for _,r in sorted([item for family in families.values() for item in family],key=lambda r:r[0])[:a.per_split]]
        if len(rows)!=a.per_split:raise ValueError('insufficient eligible source cases')
        path=a.out/(split+'.jsonl');path.write_text(''.join(json.dumps(r,ensure_ascii=False,separators=(',',':'))+'\n' for r in rows),'utf-8')
        outputs[split]=freeze.digest_file(path);counts[split]=len(rows)
    report={'schema':'cnime-primary-context-evaluation-v1','counts':counts,'outputs':outputs,'corpus_sha256':digest.hexdigest(),
            'dictionary_sha256':source['output']['sha256'],'syntax_sha256':freeze.digest_file(a.syntax),'script_sha256':freeze.digest_file(Path(__file__)),
            'sampled_before_decoding':True,'training_source_sentences_included':False,'eligible_unique_reading_words':len(readings),
            'scope':'Known model vocabulary; source-sentence split is independent, documents and words may overlap.'}
    (a.out/'manifest.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),'utf-8');print(json.dumps(report),flush=True)


if __name__=='__main__':main()
