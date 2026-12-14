# Bundled model notices

Stillroom redistributes the following model files from `worker/artifacts.json` without modifying their contents. The license texts are included alongside this notice.

| Image file | Pinned upstream model | License |
| --- | --- | --- |
| `yolox.onnx` | [OpenCV Zoo YOLOX-S](https://huggingface.co/opencv/object_detection_yolox/tree/78c368f74ce73ee28fc7a1be418a598c71b58b52) | [Apache-2.0](Apache-2.0.txt) |
| `rfdetr.onnx` | [Open Noodle RF-DETR Nano](https://huggingface.co/open-noodle/rfdetr-nano/tree/1618db5f22919339f4347d436da8c43afaf91926) | [Apache-2.0](Apache-2.0.txt) |
| `yunet.onnx` | [OpenCV Zoo YuNet](https://huggingface.co/opencv/face_detection_yunet/tree/3cc26e7f1014a5ee5d74a42acee58bafc9d0a310) | [MIT](MIT-YuNet.txt) |
| `sface.onnx` | [OpenCV Zoo SFace](https://huggingface.co/opencv/face_recognition_sface/tree/3d7082438a6e4551e840c9b2bb60b71e8da4b524) | [Apache-2.0](Apache-2.0.txt) |
| `pet.onnx` | [Open Noodle pet-recognition-small](https://huggingface.co/open-noodle/pet-recognition-small/tree/9dd4c915be29a81b116b3e30eb996c59d0e7ede0) | [Apache-2.0](Apache-2.0.txt) |
| `embeddinggemma.litertlm` | [LiteRT Community EmbeddingGemma 2 Text Vision 440M](https://huggingface.co/litert-community/embeddinggemma-2-text-vision-440m-litert-lm/tree/538e6574db281b4fe17993a3212f10c73bd678c6) | [Apache-2.0](Apache-2.0.txt) |

- **YOLOX:** Copyright (c) 2021-2022 Megvii Inc. All rights reserved. OpenCV Zoo contribution by Sri Siddarth Chakaravarthy, Google Summer of Code 2022.
- **RF-DETR Nano:** Copyright 2025 Roboflow, Inc. Open Noodle exported the [COCO-pretrained RF-DETR Nano](https://huggingface.co/Roboflow/rf-detr-nano/tree/9f201577d9415f0378084748d27e68586e6b3600) to FP32 ONNX (opset 17, batch 1, 384×384), without fine-tuning or quantization. Upstream implementation credits: [LW-DETR](https://github.com/Atten4Vis/LW-DETR) (Copyright 2024 Baidu), [DINOv2](https://github.com/facebookresearch/dinov2) (Copyright 2024 Meta Inc. and the HuggingFace Inc. team), [Deformable DETR](https://github.com/fundamentalvision/Deformable-DETR) (Copyright 2020 SenseTime), [Conditional DETR](https://github.com/Atten4Vis/ConditionalDETR) (Copyright 2021 Microsoft), and [DETR](https://github.com/facebookresearch/detr) (Copyright 2020–present Facebook, Inc.).
- **YuNet:** Wei Wu, Hanyang Peng, and Shiqi Yu, [“YuNet: A Tiny Millisecond-level Face Detector”](https://doi.org/10.1007/s11633-023-1423-y), *Machine Intelligence Research* 20, 656–665 (2023). The MIT text retains the copyright notices from the [original model source](https://github.com/ShiqiYu/libfacedetection.train/tree/a61a428929148171b488f024b5d6774f93cdbc13).
- **SFace:** Contributed by Yaoyao Zhong; ONNX conversion by Chengrui Wang.
- **Pet recognition:** Open Noodle (Gallery), with a frozen [Meta AI Research DINOv2 Small](https://huggingface.co/facebook/dinov2-small/tree/ed25f3a31f01632728cabb09d1542f84ab7b0056) backbone, also Apache-2.0.
- **EmbeddingGemma 2:** [Google DeepMind](https://huggingface.co/google/embeddinggemma-2/tree/f9972ac22e696a105c482202646979e33e4b5a1e), packaged for LiteRT-LM. The upstream model card also directs deployers to the [Gemma Prohibited Use Policy](https://ai.google.dev/gemma/prohibited_use_policy).
