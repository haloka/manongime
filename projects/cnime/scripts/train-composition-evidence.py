"""Train bounded right-neighbor and quantity-head evidence, retaining frozen exclusions."""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
from pathlib import Path
import re

spec = importlib.util.spec_from_file_location('freeze', Path(__file__).with_name('prepare-language-ranking-experiment.py'))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('freeze', 'syntax', 'exclusions-report', 'out'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--exclude', type=Path, action='append', required=True)
    parser.add_argument('--lexicon-sources-report', type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    manifest = json.loads((args.freeze / 'manifest.json').read_text(encoding='utf-8'))
    package = json.loads(args.syntax.read_text(encoding='utf-8-sig'))
    previous = json.loads(args.exclusions_report.read_text(encoding='utf-8'))
    assert previous['corpus_sha256'] == manifest['corpus_sha256']
    paths = {Path(row['path']) for row in previous['excluded_files']} | set(args.exclude)
    excluded = set()
    for path in paths:
        for line in path.read_text(encoding='utf-8-sig').splitlines():
            row = json.loads(line)
            if row.get('split') != 'train':
                excluded.update(t for t in [row.get('target'), *row.get('forbidden_complete', [])] if t)
    groups = defaultdict(list)
    for t in sorted(excluded):
        if len(t) >= 4:
            groups[t[0]].append(re.escape(t))
    forbidden = {c: re.compile('|'.join(rows)) for c, rows in groups.items()}
    known = {w for w, _, _ in package['tokenizer'] if 2 <= len(w) <= 8 and freeze.HAN.fullmatch(w)}
    source_report = json.loads(args.lexicon_sources_report.read_text(encoding='utf-8'))
    pronunciations = defaultdict(set)
    for name, expected in source_report['source_hashes'].items():
        path = Path(name)
        assert freeze.digest_file(path) == expected
        for line in path.read_text(encoding='utf-8-sig').splitlines():
            fields = line.split('\t')
            if len(fields) >= 2 and fields[0] in known:
                pronunciations[fields[1]].add(fields[0])
    ambiguous = {w for words in pronunciations.values() if len(words) >= 2 for w in words}
    totals, pairs, quantity = Counter(), Counter(), Counter()
    seen, audit, digest = set(), Counter(), hashlib.sha256()
    # Corpus numeric placeholders and Chinese cardinal units are source features only.
    numeric = re.compile(r'(?:<num>|[0-9]+(?:\.[0-9]+)?|[零〇一二两三四五六七八九十百千万亿]+)\Z')
    with Path(manifest['corpus']).open('rb') as stream:
        for index, raw in enumerate(stream, 1):
            digest.update(raw)
            tokens = raw.decode('utf-8').split()
            text = ''.join(tokens)
            split, identity = freeze.split_for(text)
            if split != 'train': audit['heldout_sentence'] += 1; continue
            if text in excluded or any(forbidden[c].search(text) for c in set(text).intersection(forbidden)):
                audit['excluded_target_span'] += 1; continue
            if identity in seen: audit['duplicate_sentence'] += 1; continue
            seen.add(identity)
            audit['training_sentence'] += 1
            heads, edges, numbers = set(), set(), set()
            for i, word in enumerate(tokens):
                if word not in known: continue
                heads.add(word)
                if i + 1 < len(tokens) and tokens[i + 1] in known:
                    edges.add((word, tokens[i + 1]))
                if i and numeric.fullmatch(tokens[i - 1]): numbers.add(word)
            totals.update(heads); pairs.update(edges); quantity.update(numbers)
            if index % 500000 == 0: print('scanned', index, flush=True)
    assert digest.hexdigest() == manifest['corpus_sha256']
    # Only lexical homophones can be replaced; other heads do not need profiles.
    eligible = {w for w in ambiguous if totals[w] >= 16}
    right_words = {right for (left,right),n in pairs.items() if left in eligible and n>=2}
    words = sorted(eligible | right_words)
    ids = {w:i for i,w in enumerate(words)}
    edges = [[ids[left],ids[right],n] for (left,right),n in sorted(pairs.items())
        if left in eligible and right in ids and n >= 2]
    evidence = {'schema': 'cnime-composition-evidence-v1',
        'source_lexicon_sha256': package['primary_context']['source_lexicon_sha256'],
        'words': words, 'totals': [totals[w] for w in words], 'edges': edges,
        'quantity_followers': {w: [totals[w], n] for w,n in sorted(quantity.items()) if n >= 8 and totals[w] >= 32},
        'corpus_sha256': digest.hexdigest()}
    assert 'composition_evidence' not in package
    package['composition_evidence'] = evidence
    target = args.out / 'quantity-syntax.json'
    target.write_text(json.dumps(package, ensure_ascii=False, separators=(',', ':')), encoding='utf-8')
    assert target.stat().st_size <= 32 * 1024 * 1024
    report = {'schema': 'cnime-composition-evidence-training-v1', 'corpus_sha256': digest.hexdigest(),
        'base_syntax_sha256': freeze.digest_file(args.syntax), 'syntax_sha256': freeze.digest_file(target),
        'trainer_sha256': freeze.digest_file(Path(__file__)), 'training_audit': dict(audit),
        'source_hashes': source_report['source_hashes'], 'eligible_homophones': len(eligible),
        'profiles': len(words), 'edges': len(edges),
        'quantity_followers': len(evidence['quantity_followers']),
        'excluded_files': [{'path': str(p.resolve()), 'sha256': freeze.digest_file(p)} for p in sorted(paths)],
        'benchmark_labels_used_as_features': False, 'system_installation_modified': False}
    (args.out / 'training-report.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps({k:v for k,v in report.items() if k!='excluded_files'}, ensure_ascii=False))

if __name__ == '__main__': main()
