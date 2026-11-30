"""Export corpus-backed quantity-frame evidence; never add a reported sentence or pinyin."""
import argparse
import hashlib
import json
from pathlib import Path
import numpy as np


def sha(path):
    with path.open('rb') as source: return hashlib.file_digest(source,'sha256').hexdigest()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for flag in ('classes','lexical','out'): parser.add_argument('--'+flag,type=Path,required=True)
    args=parser.parse_args(); args.out.mkdir(parents=True,exist_ok=False)
    tags=json.loads((args.classes/'tags.json').read_text())
    report=json.loads((args.classes/'training-report.json').read_text())
    lexical=json.loads((args.lexical/'training-report.json').read_text())
    if lexical['class_training_sha256']!=sha(args.classes/'training-report.json'): raise ValueError('source model mismatch')
    tokenizer=[]; word_tags={}
    for line in (args.classes/'tokenizer.tsv').read_text(encoding='utf-8').splitlines():
        word,frequency,tag=line.split('\t'); tokenizer.append([word,int(frequency),int(tag)]); word_tags[word]=int(tag)
    counts=np.load(args.lexical/'counts.npy')
    words=json.loads((args.lexical/'words.json').read_text(encoding='utf-8'))
    roles=dict(pronoun=tags.index('r'),adverb=tags.index('d'),quantity=tags.index('m'),classifier=tags.index('q'))
    roles['verbs']=[index for index,tag in enumerate(tags) if tag.startswith('v')]
    profiles={word:[int(row.sum()),int(row[roles['quantity']])] for word,row in zip(words,counts)
              if word_tags.get(word) in [roles['adverb'],*roles['verbs']]}
    package={'schema':'cnime-quantity-syntax-v1','base_gap_max':1.25,'wilson_z':1.96,
             'roles':roles,'total_frequency':report['tokenizer_total_frequency'],
             'tokenizer':tokenizer,'profiles':profiles,'source_class_sha256':sha(args.classes/'training-report.json'),
             'source_lexical_sha256':sha(args.lexical/'training-report.json'),
             'selection_scope':'same spelling and unchanged word anchors; existing complete choices only',
             'runtime_enabled':False}
    path=args.out/'quantity-syntax.json'; path.write_text(json.dumps(package,ensure_ascii=False,separators=(',',':')),encoding='utf-8')
    receipt={'schema':'cnime-quantity-syntax-receipt-v1','bytes':path.stat().st_size,'sha256':sha(path),
             'tokenizer_words':len(tokenizer),'word_profiles':len(profiles),'runtime_enabled':False}
    (args.out/'manifest.json').write_text(json.dumps(receipt,indent=2),encoding='utf-8')
    print(json.dumps(receipt))


if __name__=='__main__': main()
