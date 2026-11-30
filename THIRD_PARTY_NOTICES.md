# Third-Party Notices / 第三方许可声明

**当码农想要个输入法 (MaNongIme)** is licensed under the GNU General Public License v3.0 ([LICENSE](LICENSE)).

The project and its offline Windows distribution use or depend on the following third-party components and open data sources:

| Component | License | Origin / Notes |
| --- | --- | --- |
| **rime-ice (雾凇拼音)** | GPL-3.0 | <https://github.com/iDvel/rime-ice> — upstream Chinese/English lexicon material |
| **ECDICT** | MIT | <https://github.com/skywind3000/ECDICT> — English-Chinese token association data |
| **Wikidata labels & Wikimedia zh pageviews** | CC0-1.0 | <https://www.wikidata.org/> / <https://dumps.wikimedia.org/> — proper-name supplement layer (`cnime-world-names.bin`) |
| **ONNX Runtime (`onnxruntime.dll`)** | MIT | <https://github.com/microsoft/onnxruntime> — Microsoft NuGet binary; retains original Microsoft Authenticode signature |
| **Microsoft Visual C++ App-Local Runtime DLLs** | Microsoft Visual Studio Redistributable Terms (GPL-3.0 System Library exception) | `vcruntime140.dll`, `vcruntime140_1.dll`, `msvcp140.dll`, `msvcp140_1.dll`; retain original Microsoft Authenticode signatures |
| **OpenCC conversion tables** | Apache-2.0 | <https://github.com/BYVoid/OpenCC> — Simplified/Traditional conversion tables |
| **LXGW WenKai (霞鹜文楷)** | SIL OFL 1.1 | <https://github.com/lxgw/LxgwWenKai> — website display font subset |
| **Noto Serif SC (思源宋体)** | SIL OFL 1.1 | <https://github.com/notofonts/noto-cjk> — website body font subset |
| **Rust crate dependencies** | MIT / Apache-2.0 / Unicode-3.0 / BSD | Declared in `projects/cnime/Cargo.lock` |
