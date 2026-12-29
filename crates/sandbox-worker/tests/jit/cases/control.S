// NOP、B、SVC だけのまとまり。前後の CHECK を除いて、全て変換できる。

	mov	x0, #0
	mov	x8, #174		// getuid
	b	1f
	nop
	udf	#0
1:	nop
	nop
	b	3f
2:	nop
	svc	#0
	b	4f
	udf	#0
3:	b	2b			// 前の番地へ
4:	nop
	svc	#0x1234			// 番号は無視される
	svc	#0
	b	5f
	.balign	4096			// 別のページへ
5:	nop
	b	6f
	// ページをまたいで続くブロック
	.balign	4096
	.zero	4096 - 16
6:	nop
	nop
	nop
	nop
	nop
	nop
	// 64 命令を超えて続くブロック
	.rept	150
	nop
	.endr
	CHECK	"control"
