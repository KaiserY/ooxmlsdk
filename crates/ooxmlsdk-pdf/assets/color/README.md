# Office CMYK samples

`office-cmyk-to-srgb.bin` records Windows GDI+ JPEG conversion from synthetic
CMYK patches to 24-bit sRGB. The input grid has levels 0, 32, 64, 96, 128, 160,
192, 224 and 255 per channel. Each patch fills two JPEG blocks in both axes.
The measurement reads the center pixel after drawing the JPEG at source size.
The file holds RGB triplets in ascending C, M, Y, K order, with K varying fastest.

SHA-256 `4f59ef29075d9bd1a96578226b3bedf38fdbb2a12e7bf1941b123c736f36fcbc`
