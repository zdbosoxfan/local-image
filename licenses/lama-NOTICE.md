# LaMa on-device AI Remove

Copyright 2021 Samsung Research. LaMa / big-LaMa is Apache-2.0:
https://github.com/advimman/lama/blob/main/LICENSE

The FP32 ONNX export with a free height and width is Greycard's (`tools/ai/lama_export.py`,
https://github.com/jessolmstead/greycard), published under LaMa's Apache-2.0 licence at
https://huggingface.co/jessolmstead/greycard-lama: the big-lama generator with its Fourier
transforms written as matrix products and LaMa's own masking and compositing around it; the
weights are untouched.

`big-lama-dynamic-fp32.onnx`, 209,024,270 bytes; SHA-256
`5f39f5e80b91596fd50f3227858c97912dabc0ffbd4796f21ca688529abb8771`.

Local Image downloads the weights separately. Neither training photographs nor the
checkpoint are included in the application. Inference runs on ONNX Runtime. See
`docs/LAMA-MODELS.md` for the tensor contract and the large-photo policy.
