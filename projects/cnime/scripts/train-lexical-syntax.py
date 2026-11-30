"""Learn how each observed word constrains the following word class, with class backoff."""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys
import time
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'python'))
from cnime_train.character_language import HAN
spec=importlib.util.spec_from_file_location('freeze',Path(__file__).with_name('prepare-language-ranking-experiment.py'))
freeze=importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--freeze',type=Path,required=True)
    parser.add_argument('--confirmation',type=Path,required=True)
    parser.add_argument('--classes',type=Path,required=True)
    parser.add_argument('--out',type=Path,required=True)
    args=parser.parse_args()
    started=time.monotonic()
    manifest=json.loads((args.freeze/'manifest.json').read_text(encoding='utf-8'))
    tags=json.loads((args.classes/'tags.json').read_text(encoding='utf-8'))
    word_tags={}
    for line in (args.classes/'tokenizer.tsv').read_text(encoding='utf-8').splitlines():
        word,_,tag=line.split('\t'); word_tags[word]=int(tag)
    excluded={row['target'] for path in (args.freeze/'inputs.jsonl',args.confirmation/'inputs.jsonl')
              for row in [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines()] if row['split']!='train'}
    for entry in manifest['excluded_files']:
        excluded.update(json.loads(line)['target'] for line in Path(entry['path']).read_text(encoding='utf-8-sig').splitlines())
    forbidden=re.compile('|'.join(re.escape(text) for text in sorted(excluded) if text))
    args.out.mkdir(parents=True,exist_ok=False)
    counts=defaultdict(Counter)
    seen=set(); digest=hashlib.sha256(); audit=Counter()
    with Path(manifest['corpus']).open('rb') as source:
        for index,raw in enumerate(source,1):
            digest.update(raw)
            tokens=raw.decode('utf-8').split(); text=''.join(tokens)
            split,identity=freeze.split_for(text)
            if split!='train': audit['heldout_sentence']+=1; continue
            if forbidden.search(text): audit['heldout_target_span']+=1; continue
            if identity in seen: audit['duplicate_sentence']+=1; continue
            seen.add(identity); audit['training_sentence']+=1
            previous=None
            for word in [*tokens,'<end>']:
                tag=tags.index('m') if word=='<num>' else word_tags.get(word,tags.index('x')) if HAN.fullmatch(word) else 2
                if previous is not None:
                    counts[previous][tag]+=1
                    audit['word_class_edges']+=1
                previous=word if tag!=2 and len(word)<=16 else None
            if index%250000==0: print(f'scanned={index} word_types={len(counts)}',flush=True)
    if digest.hexdigest()!=manifest['corpus_sha256']: raise ValueError('corpus changed')
    words=sorted(word for word,row in counts.items() if sum(row.values())>=8)
    matrix=np.zeros((len(words),len(tags)),dtype=np.uint32)
    for index,word in enumerate(words):
        for tag,count in counts[word].items(): matrix[index,tag]=count
    np.save(args.out/'counts.npy',matrix)
    (args.out/'words.json').write_text(json.dumps(words,ensure_ascii=False),encoding='utf-8')
    report={'schema':'cnime-lexical-syntax-v1','corpus_sha256':digest.hexdigest(),
            'class_training_sha256':freeze.digest_file(args.classes/'training-report.json'),
            'training_audit':dict(audit),'minimum_word_observations':8,'retained_words':len(words),
            'score':'log P(next class | previous word) minus log P(next class | previous class)',
            'unseen_word_policy':'neutral evidence through exact class backoff',
            'word_table_sha256':freeze.digest_file(args.out/'words.json'),
            'counts_sha256':freeze.digest_file(args.out/'counts.npy'),
            'seconds':time.monotonic()-started,'runtime_enabled':False}
    (args.out/'training-report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
    print(json.dumps(report,ensure_ascii=False),flush=True)


if __name__=='__main__': main()
