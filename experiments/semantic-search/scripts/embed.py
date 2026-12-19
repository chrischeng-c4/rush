"""兩個模型的文字轉向量（torch），供準確度量測。模型只讀本機 safetensors。"""
import numpy as np
import torch
from transformers import AutoModel, AutoTokenizer

SPEC = {
    "e5": {"pool": "mean", "pad": "right", "query": "query: {}", "doc": "passage: {}"},
    "qwen": {
        "pool": "last", "pad": "right", "doc": "{}",
        "query": "Instruct: Given a search query about a code base, retrieve the function that answers it\nQuery: {}",
    },
}


def doc_text(c):
    owner = f"{c['owner']}::" if c["owner"] else ""
    return f"{c['path']}\n{owner}{c['name']}\n{c['text']}"


class Embedder:
    def __init__(self, models_dir, name, max_len=512, device="mps"):
        self.spec, self.max_len, self.device = SPEC[name], max_len, device
        path = f"{models_dir}/{name}"
        self.tok = AutoTokenizer.from_pretrained(path, local_files_only=True, trust_remote_code=False)
        self.tok.padding_side = self.spec["pad"]
        self.model = AutoModel.from_pretrained(
            path, local_files_only=True, trust_remote_code=False, use_safetensors=True,
            torch_dtype=torch.float32 if name == "e5" else torch.float16,
        ).to(device).eval()

    @torch.inference_mode()
    def __call__(self, texts, kind, batch=16):
        texts = [self.spec[kind].format(t) for t in texts]
        order = sorted(range(len(texts)), key=lambda i: len(texts[i]))
        out = [None] * len(texts)
        for s in range(0, len(order), batch):
            idx = order[s:s + batch]
            enc = self.tok([texts[i] for i in idx], padding=True, truncation=True,
                           max_length=self.max_len, return_tensors="pt").to(self.device)
            hidden = self.model(**enc).last_hidden_state.float()
            if self.spec["pool"] == "last":
                last = enc["attention_mask"].sum(1) - 1
                vec = hidden[torch.arange(len(idx), device=self.device), last]
            else:
                mask = enc["attention_mask"][..., None].float()
                vec = (hidden * mask).sum(1) / mask.sum(1)
            vec = torch.nn.functional.normalize(vec, dim=-1).cpu().numpy()
            if not np.isfinite(vec).all():
                raise ValueError(f"non-finite embedding in batch at {s}")
            for i, v in zip(idx, vec):
                out[i] = v
        return np.stack(out)
