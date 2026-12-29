// 構造体の読み書き (LD1〜LD4、ST1〜ST4、LD1R〜LD4R) と、表を引く命令

	// ---- 複数。全ての大きさと、書き戻し ----
	adr	x0, data
	mov	x1, x0
	mov	x2, #24
	mov	x3, #0
1:	add	x4, x3, x3, lsl #3
	strb	w4, [x0, x3]
	add	x3, x3, #1
	cmp	x3, #256
	b.ne	1b
	ld1	{v0.16b}, [x1], #16
	ld1	{v1.8b, v2.8b}, [x1], #16
	ld1	{v3.4h-v5.4h}, [x1], x2
	ld1	{v6.2d-v9.2d}, [x1]
	ld2	{v10.16b, v11.16b}, [x1], #32
	ld2	{v12.2s, v13.2s}, [x1]
	ld3	{v14.8b-v16.8b}, [x1], x2
	ld3	{v17.8h-v19.8h}, [x0]
	ld4	{v20.16b-v23.16b}, [x0]
	ld4	{v24.4h-v27.4h}, [x1]
	ld4	{v30.2d, v31.2d, v0.2d, v1.2d}, [x0], x2
	CHECK	"ld-multiple"
	add	x1, x1, #512
	st1	{v0.8b}, [x1], #8
	st1	{v1.16b-v4.16b}, [x1], #64
	st2	{v5.8h, v6.8h}, [x1], x2
	st3	{v7.4s-v9.4s}, [x1], #48
	st3	{v10.4h-v12.4h}, [x1]
	st4	{v13.16b-v16.16b}, [x1], x2
	st4	{v29.2d, v30.2d, v31.2d, v0.2d}, [x1]
	ldp	q17, q18, [x1]

	// ---- 1 要素と、並べる物。他の要素は残る ----
	ld1	{v1.b}[13], [x0], #1
	ld1	{v1.d}[0], [x0]
	ld2	{v2.h, v3.h}[7], [x0], x2
	ld3	{v4.s, v5.s, v6.s}[2], [x0], #12
	ld4	{v7.b, v8.b, v9.b, v10.b}[0], [x0]
	ld1r	{v11.16b}, [x0], #1
	ld2r	{v12.4h, v13.4h}, [x0]
	ld3r	{v14.4s-v16.4s}, [x0], x2
	ld4r	{v19.1d-v22.1d}, [x0]
	st1	{v23.b}[15], [x1], #1
	st2	{v24.s, v25.s}[3], [x1], #8
	st3	{v26.h, v27.h, v28.h}[4], [x1]
	st4	{v31.d, v0.d, v1.d, v2.d}[1], [x1], x2
	CHECK	"single"

	// ---- ページをまたぐ ----
	adr	x3, page2
	sub	x4, x3, #8
	st1	{v3.16b, v4.16b}, [x4]
	ld1	{v5.16b}, [x4], #16
	sub	x5, x3, #1
	st2	{v6.b, v7.b}[2], [x5], #2
	ld2r	{v8.8h, v9.8h}, [x5], x2
	sub	x5, x3, #2
	ld4r	{v23.8b-v26.8b}, [x5]
	CHECK	"across"

	// ---- TBL、TBX。表の外の番号と、V31 の次の V0 ----
	movi	v0.16b, #0x11
	movi	v29.16b, #0x57
	and	v28.16b, v21.16b, v29.16b
	mov	v31.16b, v21.16b
	tbl	v10.16b, {v20.16b}, v28.16b
	tbl	v11.8b, {v31.16b, v0.16b}, v28.8b
	tbl	v12.16b, {v20.16b-v22.16b}, v28.16b
	tbx	v13.16b, {v20.16b}, v28.16b
	tbx	v14.8b, {v20.16b-v23.16b}, v28.8b
	tbx	v28.16b, {v27.16b, v28.16b}, v28.16b
	CHECK	"table"
