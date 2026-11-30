"""Add sentence-disjoint single-token neighbor-tag counts without changing existing evidence."""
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
    for text in sorted(excluded):
        if len(text) >= 4:
            groups[text[0]].append(re.escape(text))
    forbidden = {c: re.compile('|'.join(rows)) for c, rows in groups.items()}
    tags = {w: tag for w, _, tag in package['tokenizer']}
    known = {w for w in tags if len(w) == 1 and freeze.HAN.fullmatch(w)}
    totals, frames, audit = Counter(), Counter(), Counter()
    seen, digest = set(), hashlib.sha256()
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
            heads, windows = set(), set()
            for i, word in enumerate(tokens):
                if word not in known: continue
                heads.add(word)
                if i and i + 1 < len(tokens) and tokens[i-1] in tags and tokens[i+1] in tags:
                    windows.add((word, tags[tokens[i-1]], tags[tokens[i+1]]))
            totals.update(heads)
            frames.update(windows)
            if index % 500000 == 0: print('scanned', index, flush=True)
    assert digest.hexdigest() == manifest['corpus_sha256']
    words = sorted(w for w, n in totals.items() if n >= 32)
    ids = {w: i for i, w in enumerate(words)}
    # Store sparse rows as alternating packed tag-pair/count integers. A missing
    # frame is censored below this floor; the runtime retains that upper bound.
    rows = [[] for _ in words]
    minimum_count = 2
    for (w, left, right), n in sorted(frames.items()):
        if w in ids and n >= minimum_count:
            rows[ids[w]].extend([(left << 7) | right, n])
    evidence = {'schema': 'cnime-interior-evidence-v1', 'words': words,
        'totals': [totals[w] for w in words], 'rows': rows, 'minimum_count': minimum_count}
    assert 'interior' not in package['composition_evidence']
    package['composition_evidence']['interior'] = evidence
    target = args.out / 'quantity-syntax.json'
    target.write_text(json.dumps(package, ensure_ascii=False, separators=(',', ':')), encoding='utf-8')
    assert target.stat().st_size <= 64 * 1024 * 1024, target.stat().st_size
    report = {'schema': 'cnime-interior-evidence-training-v1', 'corpus_sha256': digest.hexdigest(),
        'base_syntax_sha256': freeze.digest_file(args.syntax), 'syntax_sha256': freeze.digest_file(target),
        'trainer_sha256': freeze.digest_file(Path(__file__)), 'training_audit': dict(audit),
        'profiles': len(words), 'frames': sum(len(row)//2 for row in rows), 'bytes': target.stat().st_size,
        'excluded_files': [{'path': str(p.resolve()), 'sha256': freeze.digest_file(p)} for p in sorted(paths)],
        'benchmark_labels_used_as_features': False, 'existing_evidence_changed': False,
        'system_installation_modified': False}
    (args.out / 'training-report.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps({k: v for k, v in report.items() if k != 'excluded_files'}, ensure_ascii=False))


if __name__ == '__main__': main()
