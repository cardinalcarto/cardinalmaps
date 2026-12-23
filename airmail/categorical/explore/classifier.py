# /// script
# requires-python = ">=3.12,<3.13"
# dependencies = ["torch>=2.6", "transformers==5.22.1", "numpy>=1.26", "safetensors>=0.5"]
# ///
"""Train, evaluate or query a single-destination Explore classifier offline."""

import argparse
import hashlib
import json
import re
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from safetensors.torch import load_file, save_file
from transformers import AutoTokenizer, BertConfig, BertModel

HERE = Path(__file__).resolve().parent
VOCAB = HERE.parents[1] / "airmail/dictionaries/explore.txt"
REGULARIZATION = 10.0
BATCH = 64


def words(text):
    return re.findall(r"\w+", text.casefold())


def terms():
    """Only the canonical output names. No intent dictionaries or aliases."""
    return [
        line.split()[0]
        for line in VOCAB.read_text().splitlines()
        if line and not line.startswith(("[", "#"))
    ]


def rows(path):
    valid = set(terms())
    for line in path.read_text().splitlines():
        text, label = line.split("\t")
        parts = label.split(" & ")
        if not words(text) or not set(parts) <= valid or len(set(parts)) != len(parts):
            raise ValueError(f"Invalid row in {path}: {line}")
        yield text, " & ".join(sorted(parts))


def training(paths):
    examples = {}
    for text, target in [(name.replace("_", " "), name) for name in terms()] + [
        row for path in paths for row in rows(path)
    ]:
        if examples.setdefault(text.casefold(), target) != target:
            raise ValueError(f"Ambiguous training input: {text}")
    return examples


def fingerprint(train):
    return hashlib.sha256(json.dumps(list(train.items())).encode()).hexdigest()


def unit(x):
    return x / np.maximum(np.linalg.norm(x, axis=-1, keepdims=True), 1e-12)


def fit(x, targets):
    """One-vs-rest ridge with normalized class directions to limit frequency bias."""
    labels, ids = np.unique(targets, return_inverse=True)
    center = x.mean(axis=0)
    x = x - center
    sums = np.zeros((len(labels), x.shape[1]), dtype=np.float64)
    np.add.at(sums, ids, x)
    gram = x.T @ x
    weights = np.linalg.solve(gram + REGULARIZATION * np.eye(len(gram)), sums.T)
    return labels, center, unit(weights.T).astype(np.float32)


def forward(model, tokenizer, texts):
    batch = tokenizer(texts, padding=True, return_tensors="pt")
    return F.normalize(model(**batch).last_hidden_state[:, 0])


@torch.no_grad()
def encode(model, tokenizer, texts):
    model.eval()
    return torch.cat(
        [
            forward(model, tokenizer, texts[i : i + BATCH])
            for i in range(0, len(texts), BATCH)
        ]
    ).numpy()


def tune(model, tokenizer, train, epochs):
    """Initialize the classifier on frozen text features, then update the whole encoder."""
    texts, targets = list(train), list(train.values())
    labels, center, weights = fit(encode(model, tokenizer, texts), targets)
    y = torch.from_numpy(np.searchsorted(labels, targets))
    center = torch.from_numpy(center)
    head = torch.nn.Parameter(torch.from_numpy(weights))
    optimizer = torch.optim.AdamW(
        [
            {"params": model.parameters(), "lr": 1e-5},
            {"params": [head], "lr": 1e-3},
        ]
    )
    model.train()
    for epoch in range(epochs):
        losses = []
        for idx in torch.randperm(len(y)).split(BATCH):
            optimizer.zero_grad()
            x = forward(model, tokenizer, [texts[i] for i in idx])
            logits = 20 * F.normalize(x - center) @ F.normalize(head).T
            loss = F.cross_entropy(logits, y[idx])
            loss.backward()
            torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            optimizer.step()
            losses.append(loss.item())
        print(f"Epoch {epoch + 1} mean batch loss {np.mean(losses):.4f}", flush=True)


@torch.no_grad()
def pack(model):
    """Symmetric per-row int8 storage, with biases and layer norms kept in FP32."""
    params = {}
    for name, w in model.named_parameters():
        if w.ndim == 2:
            scale = w.abs().amax(1, keepdim=True).clamp_min(1e-12) / 127
            q = (w / scale).round().to(torch.int8)
            w.copy_(q * scale)
            params[name] = q
            params[name + ".scale"] = scale
        else:
            params[name] = w.detach().contiguous()
    return params


def train_model(args):
    train = training(args.data)
    tokenizer = AutoTokenizer.from_pretrained(args.encoder, local_files_only=True)
    model = BertModel.from_pretrained(args.encoder, local_files_only=True)
    # BGE uses the CLS state before BERT's pooler.
    model.pooler = None
    torch.manual_seed(args.seed)
    print(
        len(train),
        "training examples,",
        len(set(train.values())),
        "classes",
        flush=True,
    )
    if args.epochs:
        tune(model, tokenizer, train, args.epochs)
    # Refit after quantizing, so the class directions are learned in the
    # actual feature space used by the saved classifier.
    params = pack(model)
    labels, center, weights = fit(
        encode(model, tokenizer, list(train)), list(train.values())
    )
    args.output.mkdir(parents=True, exist_ok=True)
    model.config.save_pretrained(args.output)
    tokenizer.save_pretrained(args.output)
    params.update(
        center=torch.from_numpy(center),
        classifier=torch.from_numpy(weights).contiguous(),
    )
    save_file(params, args.output / "classifier.safetensors")
    (args.output / "labels.json").write_text(
        json.dumps(labels.tolist(), indent=2) + "\n"
    )
    (args.output / "training.json").write_text(
        json.dumps(
            {
                "examples": len(train),
                "data_sha256": fingerprint(train),
                "epochs": args.epochs,
                "seed": args.seed,
                "ridge": REGULARIZATION,
            },
            indent=2,
        )
        + "\n"
    )


def load(path):
    tokenizer = AutoTokenizer.from_pretrained(path, local_files_only=True)
    model = BertModel(
        BertConfig.from_pretrained(path, local_files_only=True), add_pooling_layer=False
    )
    labels = np.array(json.loads((path / "labels.json").read_text()))
    params = load_file(path / "classifier.safetensors")
    center = params.pop("center").numpy()
    weights = params.pop("classifier").numpy()
    for key in list(params):
        if key.endswith(".scale"):
            name = key.removesuffix(".scale")
            params[name] = params[name] * params.pop(key)
    model.load_state_dict(params)
    if weights.shape != (len(labels), model.config.hidden_size):
        raise ValueError("Incompatible class weights and labels")

    def scores(texts):
        return unit(encode(model, tokenizer, texts) - center) @ weights.T

    return labels, scores


def inverse_temperature(scores, gold):
    """Fit a single softmax scale by minimizing development cross-entropy."""
    # The derivative is monotone. Subtract the row maximum for a stable softmax.
    x = scores.astype(np.float64)
    x -= x.max(axis=1, keepdims=True)
    correct = x[np.arange(len(x)), gold]
    lo, hi = 0.0, 300.0
    for _ in range(50):
        scale = (lo + hi) / 2
        prob = np.exp(scale * x)
        expected = (prob * x).sum(axis=1) / prob.sum(axis=1)
        if (expected - correct).mean() > 0:
            hi = scale
        else:
            lo = scale
    return (lo + hi) / 2


def bundle(path, labels, scores, output):
    """Package the classifier and its calibration together for the mobile builds."""
    texts, targets = zip(*rows(HERE / "dev.tsv"))
    ids = [labels.tolist().index(name) for name in targets]
    scale = inverse_temperature(scores(list(texts)), ids)
    params = load_file(path / "classifier.safetensors")
    params["inverse_temperature"] = torch.tensor([scale], dtype=torch.float32)
    params["labels"] = torch.frombuffer(
        bytearray("\n".join(labels).encode()), dtype=torch.uint8
    )
    params["tokenizer"] = torch.frombuffer(
        bytearray((path / "tokenizer.json").read_bytes()), dtype=torch.uint8
    )
    save_file(params, output)
    print(f"Bundled {len(labels)} classes with inverse temperature {scale:.6f}")


def evaluate(labels, scores, args):
    train = training(args.data)
    metadata = json.loads(((args.load or args.output) / "training.json").read_text())
    if fingerprint(train) != metadata["data_sha256"]:
        raise ValueError("Pass the same --data as training to check for overlap")
    seen = {tuple(words(q)) for q in train}
    vocab = {w for q in seen for w in q}
    for path in args.evaluate:
        examples = list(rows(path))
        disjoint = [(q, t) for q, t in examples if tuple(words(q)) not in seen]
        if not disjoint:
            raise ValueError(f"No held-out inputs in {path}")
        texts, gold = zip(*disjoint)
        values = scores(list(texts))
        order = np.argsort(-values)[:, :3]
        prediction = labels[order]
        hits = prediction == np.array(gold)[:, None]
        novel = np.array([bool(set(words(q)) - vocab) for q in texts])
        print(
            path.name,
            "excluded overlaps",
            len(examples) - len(texts),
            "missing labels",
            sorted(set(gold) - set(labels)),
        )
        for name, mask in [
            ("Disjoint", np.ones(len(texts), dtype=bool)),
            ("Novel word", novel),
        ]:
            match = hits[mask]
            print(
                name,
                "n",
                len(match),
                "top 1",
                match[:, 0].sum(),
                "top 3",
                match.any(axis=1).sum(),
            )
        if args.verbose:
            for q, target, guesses in zip(texts, gold, prediction):
                print(q, target, *guesses, sep="\t")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--encoder", type=Path, help="Train from local BAAI/bge-small-en-v1.5"
    )
    mode.add_argument("--load", type=Path, help="Use an exported classifier")
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--bundle", type=Path, help="Write calibrated mobile safetensors"
    )
    parser.add_argument(
        "--data", type=Path, action="append", help="Training TSV, repeatable"
    )
    parser.add_argument(
        "--epochs", type=int, default=0, help="Zero freezes the encoder"
    )
    parser.add_argument("--seed", type=int, default=7)
    parser.add_argument("--evaluate", type=Path, action="append", default=[])
    parser.add_argument("--query", action="append", default=[])
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args()
    if args.data is None:
        args.data = [HERE / "train.tsv", HERE / "indirect.tsv"]
    if args.encoder:
        if (
            args.output is None
            or args.epochs < 0
            or args.output.resolve() == args.encoder.resolve()
        ):
            parser.error("Supply a separate --output and a nonnegative epoch count")
        train_model(args)
    elif args.output:
        parser.error("--output requires --encoder")
    if args.evaluate or args.query or args.bundle:
        labels, scores = load(args.load or args.output)
        if args.bundle:
            bundle(args.load or args.output, labels, scores, args.bundle)
        if args.evaluate:
            evaluate(labels, scores, args)
        if args.query:
            for q, row in zip(args.query, scores(args.query)):
                print(
                    q,
                    [
                        (str(labels[i]), round(float(row[i]), 4))
                        for i in (-row).argsort()[:3]
                    ],
                )


if __name__ == "__main__":
    main()
