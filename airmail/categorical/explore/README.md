# Training the English Explore destination classifier

Explore runs this classifier locally on iOS and Android. Each query selects one of 555 classes. The 549 canonical Explore terms each supply one seed example. Six classes describe specific combinations such as `climbing & sports_center`. The model learns these as whole destinations. It doesn't compose arbitrary expressions.

The encoder is [BAAI/bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5/tree/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a). Inference uses unit-length CLS features, subtracts the training mean, then compares the normalized result with learned class directions. Training uses multi-output ridge regression. Normalizing each weight vector tempers the effect of uneven class sizes. Scores are cosine similarities, not probabilities. A query outside the vocabulary still gets a prediction.

## Results

Each cell gives the number correct at rank one and within three guesses. All comparisons use the same disjoint inputs. The test set was scored after choosing the frozen encoder with the expanded training set on development accuracy. Treat both sets as regression data from here on.

| Training | Development, 190 | Test, 138 | Test with at least one new word, 70 |
|---|---:|---:|---:|
| Initial examples, frozen encoder | 168 / 181 | 103 / 118 | 50 / 59 |
| Initial examples, one epoch | 170 / 181 | 104 / 117 | 51 / 58 |
| Expanded examples, frozen encoder | 174 / 182 | 120 / 128 | 56 / 62 |
| Expanded examples, one epoch | 173 / 183 | 122 / 129 | 57 / 63 |

A separate baseline compared each query to the embedding of each output name, replacing underscores and conjunctions with spaces. It achieved 72 / 93 on the test set with the frozen, quantized encoder. The larger gain came from varying the training data. Two correct answers separate the trained heads with and without encoder updates on this test, too little to establish which will work better in production.

See [all top-one errors](errors.md) for both sets. Test results describe synthetic English queries with one intended label. These aren't user logs or a test of unsupported requests. A strict label can penalize a reasonable broader interpretation. There is no guarantee of coverage in actual map data.

## Choosing when to ask

The mobile bundle uses the expanded, one-epoch version. For this later UI decision we had already seen the test results. We fitted one inverse temperature per model by minimizing cross-entropy on 190 development queries. The bundled scale is 26.594038. Apply softmax to all 555 scaled scores. At 90% or higher for the leading class, show its canonical label as a selected chip. Otherwise offer the three highest scores.

On development data the tuned model automatically selected 154 correct out of 156 and offered the intended choice in 27 of the other 34. The frozen version got 148 of 150 and 32 of 40. The tuned version required six fewer decisions for the same number of incorrect automatic choices. These are in-sample calibration results. On the 138 test queries, the [native implementation](../../../crates/geocoder_flutter/src/classifier.rs) got 92 of 93 automatic and 37 of 45 among alternatives.

## Using the bundled model

The mobile builds and native classifier tests embed
[`explore.safetensors`](../../../crates/geocoder_flutter/models/explore.safetensors).
This file is tracked with Git LFS. Install Git LFS before checkout.
For an existing clone, run the following from the repository root.

```sh
git lfs pull --include="crates/geocoder_flutter/models/explore.safetensors"
git lfs ls-files --long
```

A `*` next to the model indicates that its contents are present locally.
When updating the model, stage the exported file normally and use
`git lfs status` to confirm that Git staged an LFS object before committing.

## Reproduction

Run from `airmail/categorical`. The local experiments used Python 3.12, CPU PyTorch 2.15, Transformers 5.22.1, NumPy 2.5.4 and safetensors 0.8. Obtain the pinned public checkpoint once. The script itself only opens local files.

```sh
mkdir -p data/bge
for file in model.safetensors config.json tokenizer.json tokenizer_config.json special_tokens_map.json vocab.txt
do
  curl -fLsS "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/$file" -o "data/bge/$file"
done
uv run --script explore/classifier.py --encoder data/bge --output data/explore \
  --evaluate explore/dev.tsv --evaluate explore/test.tsv
uv run --script explore/classifier.py --encoder data/bge --epochs 1 --output data/explore-tuned \
  --evaluate explore/dev.tsv --evaluate explore/test.tsv
uv run --script explore/classifier.py --load data/explore-tuned --query 'bouldering gym' --query 'powerlifting gym'
uv run --script explore/classifier.py --load data/explore-tuned \
  --bundle ../../crates/geocoder_flutter/models/explore.safetensors
```

For the initial examples alone pass `--data explore/train.tsv` during both training and evaluation. Use `--verbose` with `--evaluate` for individual rankings. Evaluation checks a training-data fingerprint to prevent evaluating with a different overlap filter. Inference with `--query` requires only the exported directory. Run `python explore/test_classifier.py` in the same Python environment for a tiny train, export and reload check and corpus checks.

Each exported directory is about 35 MB with one scale per row for int8 matrix storage. The script expands these weights to float32 for inference and fits the final head after quantizing. Storage size does not predict RAM use. Intermediate checkpoints stay in the ignored `data/` directory. The mobile bundle includes the tokenizer, class names and calibration scale alongside the weights.

## Audit of training choices and exceptions

- Supervised subagents wrote [1,753 initial examples](train.tsv) and [1,336 additional examples](indirect.tsv). A separate subagent wrote [development](dev.tsv) and [test](test.tsv) queries from the canonical vocabulary without seeing training data or predictions. Three development queries and one test query duplicated training wording after punctuation and case normalization and were excluded from every comparison. A new word means any word absent from both training sets and the class names. This is a rough proxy for novelty. It can include spelling variants or incidental words.
- All individual label choices are in the TSVs. Only canonical names are read from the vocabulary. No aliases, phrase dictionaries, nearest-example index, query-specific overrides, score thresholds or OSM heuristics participate in prediction. The boulder word family and water polo were deliberately held out of supervised training. The pretrained encoder may have encountered both. Bouldering was a known development goal.
- The six combination labels describe a climbing gym, tennis court, pickleball court, soccer field, basketball court and running track. The other 64 canonical terms outside the 485 destination classes with synthetic examples have only their own names to learn from. There was no separate training effort on preferences or Boolean expressions.
- The development experiments used ridge regularization 10, a batch size of 64 and seed 7. Optional fine-tuning initializes a cosine classifier from the frozen features and updates all encoder layers with cross-entropy, logit scale 20, AdamW learning rates 0.00001 for the encoder and 0.001 for the head, and encoder gradient clipping at 1. The final head is refit on the packed encoder. Additional exploratory runs with paired contrastive learning and leave-one-out class prototypes did not improve initial development top-one accuracy. Neither is in the training path.
- A separate water polo probe still predicts a water park with both models. The benchmark only includes representable destinations. There is no specific water polo class.
