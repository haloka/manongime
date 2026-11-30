"""Feature-only candidate ranking: no candidate text or reported-phrase IDs enter the classifier."""
from __future__ import annotations
import numpy as np
from .character_language import CharacterLanguageModel
from .class_language import ClassLanguageModel
from .lexical_syntax import LexicalSyntaxModel


class EvidenceFeatures:
    def __init__(self,character,reverse,classes,lexical):
        self.character=CharacterLanguageModel(character)
        self.reverse=CharacterLanguageModel(reverse)
        self.classes=ClassLanguageModel(classes)
        self.lexical=LexicalSyntaxModel(lexical,self.classes)
        self.names=['base','forward','reverse','pos_sum','pos_mean','pos_association','word_class_16','word_class_64','word_class_256']
        self.names += ['delta_'+name for name in self.names.copy()]
        self.names += ['characters','terms','coverage','generation_log_rank','correction_cost','is_baseline','is_direct','known_characters']
        self.names += [f'{position}_tag_{tag}' for position in ('first','last','fraction') for tag in self.classes.tags]

    def encode(self,case):
        rows=case['candidates']; texts=[row['text'] for row in rows]; context=case['context']
        forward=self.character.score_batch(texts,context)
        reverse=self.reverse.score_batch([text[::-1] for text in texts],boundary=False)
        pos=self.classes.score_batch(texts,context)
        lexical=[self.lexical.score_batch(texts,context,strength) for strength in (16.0,64.0,256.0)]
        base=np.array([row['base_log_score']-3.0*row['correction_cost']/100.0 for row in rows])
        signals=np.column_stack([base,[value for value,_ in forward],[value for value,_ in reverse],pos['sum'],pos['mean'],pos['association'],*lexical])
        baseline=case['baseline_index']
        baseline_signals=signals[baseline] if baseline>=0 else np.zeros(signals.shape[1])
        structural=np.array([[len(row['text']),row['term_count'],row['lexical_covered_syllables']/max(1,row['total_syllables']),
                              np.log1p(row['generation_rank']),row['correction_cost']/100.0,float(index==baseline),
                              float(row['score_kind']=='LexiconFrequency'),float(not forward[index][1])]
                             for index,row in enumerate(rows)])
        tags=np.zeros((len(rows),len(self.classes.tags)*3))
        for index,text in enumerate(texts):
            sequence=self.classes.tokenize(text)
            if not sequence: continue
            width=len(self.classes.tags)
            tags[index,sequence[0]]=1; tags[index,width+sequence[-1]]=1
            for tag in sequence: tags[index,2*width+tag]+=1/len(sequence)
        features=np.column_stack([signals,signals-baseline_signals,structural,tags]).astype(np.float32)
        eligible=np.array([len(text)>=3 and not bad for text,(_,bad) in zip(texts,forward)])
        direct=baseline>=0 and rows[baseline]['score_kind']=='LexiconFrequency'
        return features,eligible,direct

    def close(self):
        self.character.close(); self.reverse.close()


def build_ranker(width,hidden):
    import torch
    if hidden==0:
        return torch.nn.Linear(width,1)
    return torch.nn.Sequential(torch.nn.Linear(width,hidden),torch.nn.Tanh(),torch.nn.Linear(hidden,1))


def select_candidate(scores,baseline,eligible,direct,margin):
    if baseline<0 or direct or not eligible[baseline]: return baseline
    choices=np.where(eligible,scores,-np.inf)
    proposed=int(np.argmax(choices))
    return proposed if proposed!=baseline and choices[proposed]-choices[baseline]>=margin else baseline
