"""One-off: makes src-tauri/models/yamnet.onnx from Google's official YAMNet weights.

    pip install h5py onnx numpy
    curl -LO https://storage.googleapis.com/audioset/yamnet.h5
    python scripts/yamnet_to_onnx.py yamnet.h5 src-tauri/models/yamnet.onnx

YAMNet is MobileNet v1 (Apache-2.0, see src-tauri/models/NOTICE). The network is small
enough to write out by hand, so there is no TensorFlow or tf2onnx install. The ONNX file
takes one log-mel patch [n, 1, 96, 64] and gives 521 class scores; Tune computes the
patch itself (src-tauri/src/classify/yamnet.rs).
"""

import hashlib
import sys

import h5py
import numpy as np
from onnx import TensorProto, checker, helper, numpy_helper, save

H5_SHA256 = "13c3308955bbfaef262f175ac9c40e47b134573a93984f009220dd7cc12a1744"
BN_EPSILON = 1e-4  # params.py: batchnorm_epsilon
# yamnet.py: stride of each layer. Layer 1 is a 3x3 conv; layers 2 to 14 are a 3x3
# depthwise conv (with this stride) and then a 1x1 conv.
STRIDES = [2, 1, 2, 1, 2, 1, 2, 1, 1, 1, 1, 1, 2, 1]

src, dst = sys.argv[1], sys.argv[2]
with open(src, "rb") as f:
    assert hashlib.sha256(f.read()).hexdigest() == H5_SHA256, "not the official yamnet.h5"
h5 = h5py.File(src, "r")
nodes, weights = [], []


def conv(name, kernel, x, stride, depthwise):
    """Conv + batch norm + ReLU. The batch norm (no scale) folds into the conv."""
    k = h5[f"{name}/{name}/{kernel}:0"][:]
    bn = lambda v: h5[f"{name}/bn/{name}/bn/{v}:0"][:]
    inv_std = 1 / np.sqrt(bn("moving_variance") + BN_EPSILON)
    # Keras: (h, w, in, out), or (h, w, channels, 1) for depthwise. ONNX: (out, in/group, h, w).
    w = k.transpose(2, 3, 0, 1) if depthwise else k.transpose(3, 2, 0, 1)
    w = w * inv_std[:, None, None, None]
    b = bn("beta") - bn("moving_mean") * inv_std
    weights.append(numpy_helper.from_array(w.astype(np.float32), f"{name}/w"))
    weights.append(numpy_helper.from_array(b.astype(np.float32), f"{name}/b"))
    nodes.append(
        helper.make_node(
            "Conv",
            [x, f"{name}/w", f"{name}/b"],
            [f"{name}/conv"],
            # Same as TensorFlow's "SAME": the odd pad cell goes at the end.
            auto_pad="SAME_UPPER",
            strides=[stride, stride],
            group=w.shape[0] if depthwise else 1,
        )
    )
    nodes.append(helper.make_node("Relu", [f"{name}/conv"], [f"{name}/relu"]))
    return f"{name}/relu"


x = conv("layer1/conv", "kernel", "mel", STRIDES[0], False)
for i, stride in enumerate(STRIDES[1:], start=2):
    x = conv(f"layer{i}/depthwise_conv", "depthwise_kernel", x, stride, True)
    x = conv(f"layer{i}/pointwise_conv", "kernel", x, 1, False)

weights.append(numpy_helper.from_array(h5["logits/logits/kernel:0"][:], "logits/w"))
weights.append(numpy_helper.from_array(h5["logits/logits/bias:0"][:], "logits/b"))
nodes += [
    helper.make_node("GlobalAveragePool", [x], ["pool"]),
    helper.make_node("Flatten", ["pool"], ["flat"]),
    helper.make_node("Gemm", ["flat", "logits/w", "logits/b"], ["logits"]),
    helper.make_node("Sigmoid", ["logits"], ["scores"]),
]
graph = helper.make_graph(
    nodes,
    "yamnet",
    [helper.make_tensor_value_info("mel", TensorProto.FLOAT, ["n", 1, 96, 64])],
    [helper.make_tensor_value_info("scores", TensorProto.FLOAT, ["n", 521])],
    weights,
)
# An old opset and IR version, so any ONNX Runtime can read the file.
model = helper.make_model(graph, opset_imports=[helper.make_opsetid("", 13)], ir_version=8)
checker.check_model(model)
save(model, dst)
print(f"wrote {dst}")
