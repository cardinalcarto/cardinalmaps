//! Single-request BGE encoder and Explore destination head, exported by
//! airmail/categorical/explore/classifier.py. No padding or causal mask.
//! Decode only the token rows we use and one dense matrix at a time. Keeping
//! all the weights expanded would cost another ~130 MiB on the phone.
use std::sync::LazyLock;

use airmail::explore::{self, Query};
use anyhow::{Result, ensure};
use safetensors::{Dtype, SafeTensors};
use tokenizers::Tokenizer;
use xn::{CpuDevice, CpuTensor};

pub(crate) enum Prediction {
    Select(Query),
    Choices(Vec<Query>),
}

type Matrix = CpuTensor<f32>;
const WIDTH: usize = 384;
const HEADS: usize = 12;
const DEPTH: usize = WIDTH / HEADS;

struct Model {
    params: SafeTensors<'static>,
    tokenizer: Tokenizer,
    classes: Vec<Query>,
    inverse_temperature: f32,
}

fn normalize(values: &mut [f32]) {
    let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
    for v in values {
        *v /= norm;
    }
}

impl Model {
    fn load(bytes: &'static [u8]) -> Result<Self> {
        let params = SafeTensors::deserialize(bytes)?;
        let tokenizer = Tokenizer::from_bytes(params.tensor("tokenizer")?.data())
            .map_err(anyhow::Error::from_boxed)?;
        let classes = std::str::from_utf8(params.tensor("labels")?.data())?
            .lines()
            .map(explore::parse)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(params.tensor("classifier")?.shape() == [classes.len(), WIDTH]);
        let inverse_temperature =
            f32::from_le_bytes(params.tensor("inverse_temperature")?.data().try_into()?);
        ensure!(inverse_temperature.is_finite() && inverse_temperature > 0.0);
        Ok(Self {
            params,
            tokenizer,
            classes,
            inverse_temperature,
        })
    }

    fn floats(&self, name: &str) -> Result<Vec<f32>> {
        let w = self.params.tensor(name)?;
        ensure!(w.dtype() == Dtype::F32);
        Ok(w.data()
            .chunks_exact(4)
            .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
            .collect())
    }

    fn vector(&self, name: &str) -> Result<Matrix> {
        let v = self.floats(name)?;
        let n = v.len();
        Ok(Matrix::from_vec(v, n, &CpuDevice)?)
    }

    fn rows(&self, name: &str, indices: impl Iterator<Item = usize>) -> Result<Matrix> {
        let q = self.params.tensor(name)?;
        let &[n, width] = q.shape() else {
            anyhow::bail!("invalid matrix")
        };
        let scales = self.floats(&format!("{name}.scale"))?;
        ensure!(q.dtype() == Dtype::I8 && n == scales.len() && width > 0);
        let mut data = Vec::with_capacity(indices.size_hint().0 * width);
        for i in indices {
            ensure!(i < n);
            let scale = scales[i];
            data.extend(
                q.data()[i * width..(i + 1) * width]
                    .iter()
                    .map(|&v| (v as i8) as f32 * scale),
            );
        }
        Ok(Matrix::from_vec(data, ((), width), &CpuDevice)?)
    }

    fn dense(&self, x: &Matrix, name: &str) -> Result<Matrix> {
        let bias = self.vector(&format!("{name}.bias"))?;
        let w = self.rows(&format!("{name}.weight"), 0..bias.dims1()?)?;
        Ok(x.matmul_t(&w)?.broadcast_add(&bias)?)
    }

    fn norm(&self, x: &Matrix, name: &str) -> Result<Matrix> {
        Ok(x.layer_norm(
            &self.vector(&format!("{name}.LayerNorm.weight"))?,
            &self.vector(&format!("{name}.LayerNorm.bias"))?,
            1e-12,
        )?)
    }

    fn scores(&self, text: &str) -> Result<Vec<f32>> {
        ensure!(text.len() <= 512 && text.chars().any(char::is_alphanumeric));
        let tokens = self
            .tokenizer
            .encode(text, true)
            .map_err(anyhow::Error::from_boxed)?;
        let n = tokens.len();
        ensure!((3..=512).contains(&n));
        let words = self.rows(
            "embeddings.word_embeddings.weight",
            tokens.get_ids().iter().map(|&v| v as usize),
        )?;
        let pos = self.rows("embeddings.position_embeddings.weight", 0..n)?;
        let kind = self.rows("embeddings.token_type_embeddings.weight", 0..1)?;
        let x = words.broadcast_add(&kind)?.add(&pos)?;
        let mut x = self.norm(&x, "embeddings")?;
        for layer in 0..12 {
            let p = format!("encoder.layer.{layer}");
            let project = |name| -> Result<Matrix> {
                let t = self.dense(&x, &format!("{p}.attention.self.{name}"))?;
                Ok(t.reshape((n, HEADS, DEPTH))?
                    .transpose(0, 1)?
                    .contiguous()?)
            };
            let (q, k, v) = (project("query")?, project("key")?, project("value")?);
            let a = q
                .matmul_t(&k)?
                .scale(1.0 / (DEPTH as f32).sqrt())?
                .softmax()?;
            let ctx = a
                .matmul(&v)?
                .transpose(0, 1)?
                .reshape((n, WIDTH))?
                .contiguous()?;
            let att = self.dense(&ctx, &format!("{p}.attention.output.dense"))?;
            let h = self.norm(&x.add(&att)?, &format!("{p}.attention.output"))?;
            let ff = self
                .dense(&h, &format!("{p}.intermediate.dense"))?
                .gelu_erf()?;
            let out = self.dense(&ff, &format!("{p}.output.dense"))?;
            x = self.norm(&h.add(&out)?, &format!("{p}.output"))?;
        }

        let mut cls = x.narrow(0, 0..1)?.contiguous()?.to_vec()?;
        normalize(&mut cls);
        for (x, mean) in cls.iter_mut().zip(self.floats("center")?) {
            *x -= mean;
        }
        normalize(&mut cls);
        Ok(self
            .floats("classifier")?
            .chunks_exact(WIDTH)
            .map(|row| row.iter().zip(&cls).map(|(w, x)| w * x).sum())
            .collect())
    }
}

// An unhydrated Git LFS pointer would otherwise compile and disable
// every typed search at runtime. LFS pointer files are at most 1 KiB.
const WEIGHTS: &[u8] = include_bytes!("../models/explore.safetensors");
const _: () = assert!(
    WEIGHTS.len() > 1024,
    "Explore classifier weights missing. Install Git LFS and run git lfs pull."
);

static MODEL: LazyLock<Option<Model>> = LazyLock::new(|| Model::load(WEIGHTS).ok());

// Calibrate across the entire class space. Taking the softmax of just
// three scores would overstate confidence on unfamiliar requests.
fn ranked(scores: &[f32], scale: f32) -> Option<(Vec<usize>, f32)> {
    if scores.len() < 3 || !scores.iter().all(|v| v.is_finite()) {
        return None;
    }
    let mut order: Vec<_> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    order.truncate(3);
    let best = scores[order[0]];
    let sum = scores
        .iter()
        .map(|s| ((s - best) * scale).exp())
        .sum::<f32>();
    Some((order, 1.0 / sum))
}

pub(crate) fn classify(text: &str) -> Option<Prediction> {
    let model = MODEL.as_ref()?;
    let scores = model.scores(text).ok()?;
    let (order, confidence) = ranked(&scores, model.inverse_temperature)?;
    if confidence >= 0.90 {
        Some(Prediction::Select(model.classes[order[0]].clone()))
    } else {
        Some(Prediction::Choices(
            order
                .into_iter()
                .map(|i| model.classes[i].clone())
                .collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_uses_all_classes() {
        let (order, probability) = ranked(&[0.0, 3.0, 0.0, 0.0], 1.0).unwrap();
        assert_eq!(order, [1, 0, 2]);
        assert!(probability < 0.9);
        assert!(ranked(&[f32::NAN, 0.0, 0.0], 1.0).is_none());
        assert!(classify("??").is_none());
    }

    #[test]
    fn exported_scores_and_calibration_match_python() -> Result<()> {
        let model = MODEL.as_ref().expect("invalid model");
        for (text, label, expected, probability) in [
            ("bouldering gym", "climbing & sports_center", 0.4340, 0.714),
            ("bouldering", "climbing", 0.4788, 0.963),
            ("powerlifting gym", "gym", 0.4405, 0.877),
        ] {
            let scores = model.scores(text)?;
            let (order, p) = ranked(&scores, model.inverse_temperature).unwrap();
            assert_eq!(model.classes[order[0]], explore::parse(label)?);
            assert!((scores[order[0]] - expected).abs() < 0.001);
            assert!((p - probability).abs() < 0.002, "{text}: {p}");
            match classify(text).expect("bundled classifier") {
                Prediction::Select(query) => {
                    assert!(probability >= 0.90);
                    assert_eq!(query, explore::parse(label)?);
                }
                Prediction::Choices(choices) => {
                    assert!(probability < 0.90);
                    assert_eq!(choices.len(), 3);
                    assert_eq!(choices[0], explore::parse(label)?);
                }
            }
        }
        Ok(())
    }
}
