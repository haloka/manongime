"""Word-conditioned syntax evidence; sparse words back off without receiving a rarity penalty."""
import json
import hashlib
import numpy as np
from pathlib import Path
from .character_language import BITS, HAN, exact_lookup


class LexicalSyntaxModel:
    def __init__(self,root,classes):
        root=Path(root)
        report=json.loads((root/'training-report.json').read_text(encoding='utf-8'))
        for name,key in (('words.json','word_table_sha256'),('counts.npy','counts_sha256')):
            with (root/name).open('rb') as source:
                if hashlib.file_digest(source,'sha256').hexdigest()!=report[key]:
                    raise ValueError('word-conditioned syntax parameter identity changed')
        if classes.training_identity!=report['class_training_sha256']:
            raise ValueError('word-conditioned syntax uses a different class model')
        self.words={word:index for index,word in enumerate(json.loads((root/'words.json').read_text(encoding='utf-8')))}
        self.counts=np.load(root/'counts.npy')
        if self.counts.dtype!=np.uint32 or self.counts.shape!=(len(self.words),len(classes.tags)):
            raise ValueError('word-conditioned syntax matrix shape or type is invalid')
        self.totals=self.counts.sum(axis=1)
        self.classes=classes

    def score_batch(self,texts,context='',strength=64.0):
        if strength<=0: raise ValueError('backoff strength must be positive')
        spans=HAN.findall(context)
        context_words,context_tags=self.classes.segment(spans[-1][-64:] if spans and context.endswith(spans[-1]) else '')
        initial=(context_words[-1],context_tags[-1]) if context_words else None
        queries=[]; owners=[]; row_ids=[]; next_tags=[]
        for owner,text in enumerate(texts):
            words,tags=self.classes.segment(text)
            previous=initial
            for word,tag in zip(words,tags):
                if previous and previous[0] in self.words:
                    queries.append((previous[1]<<BITS)|tag); owners.append(owner)
                    row_ids.append(self.words[previous[0]]); next_tags.append(tag)
                previous=(word,tag)
        if not queries: return np.zeros(len(texts))
        query=np.asarray(queries,dtype=np.uint64)
        keys,observed,contexts,backoff=self.classes.orders[0]
        prior=exact_lookup(keys,observed,query,0.0)+exact_lookup(contexts,backoff,query>>np.uint64(BITS),1.0)*self.classes.unigram[np.array(next_tags)]
        probability=(self.counts[row_ids,next_tags]+strength*prior)/(self.totals[row_ids]+strength)
        evidence=np.log(np.maximum(probability,1e-30))-np.log(np.maximum(prior,1e-30))
        return np.bincount(owners,weights=evidence,minlength=len(texts))
