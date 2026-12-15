# Greycard Remove (RORem) on-device AI Remove

RORem (Li et al., CVPR 2025, https://github.com/leeruibin/RORem and
https://huggingface.co/LetsThink/RORem, revision 22d02de) is a fine-tune of Stable Diffusion XL
inpainting (https://huggingface.co/diffusers/stable-diffusion-xl-1.0-inpainting-0.1), made from
Stability AI's SDXL base 1.0. Its weights carry the CreativeML Open RAIL++-M License, with the
use-based restrictions of its Attachment A, which bind whoever uses the model. The paper also
names two training sets whose terms may bear on the weights: MuLAn (CC BY-NC-SA 4.0) and DIV2K
(academic research only). The licence and Greycard's note on it are in
`licenses/rorem-LICENSE.txt`.

The fp16 ONNX export is Greycard's (https://github.com/jessolmstead/greycard), published at
https://huggingface.co/jessolmstead/greycard-rorem (revision
1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896): the UNet traced at fixed 512 and 1024 and converted
to fp16 with `conv_in` padded from 9 input channels to 12 with zero weights, the VAE's encoder
and decoder at each size, and the empty prompt's embeddings kept as constants. Its four-step
variant, an LCM LoRA distilled from RORem-mixed by Greycard after Latent Consistency Models (Luo
et al., 2023), is published at https://huggingface.co/jessolmstead/greycard-rorem-fast
(revision b3551ec94e811043db42dae7ee9fdb11a9e6dc49) under the same licence.

Local Image does not ship these weights. They are a separate download, offered with their
licence named in Preferences › AI › On-device Tools, and are never part of the GPL program.
Inference runs on ONNX Runtime's WebGPU provider.
