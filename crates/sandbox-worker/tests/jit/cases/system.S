// システムレジスタ。EL0 から読める物と、書いても残らないビット
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- NZCV and TPIDR by MRS and MSR ----
	mov	x0, #0x60000000
	msr	nzcv, x0
	mrs	x1, nzcv
	cset	x2, eq
	cset	x3, cs
	mrs	x16, tpidr_el0
	mov	x17, #0x1234
	msr	tpidr_el0, x17
	mrs	x18, tpidr_el0
	msr	tpidr_el0, x16
	mrs	x24, ctr_el0
	mrs	x25, dczid_el0
	CHECK	"nzcv-tpidr"

	// ---- the system registers kwemu gives EL0 a fixed value of ----
	mrs	x0, tpidrro_el0
	mrs	x1, cntfrq_el0
	mrs	x2, midr_el1
	mrs	x3, mpidr_el1
	mrs	x4, revidr_el1
	mrs	x5, id_aa64pfr0_el1
	mrs	x6, id_aa64dfr0_el1
	mrs	x7, id_aa64mmfr0_el1
	mrs	x8, id_aa64isar1_el1		// kwemu's: JSCVT where enabled
	mrs	x9, S3_0_C0_C4_4		// ID_AA64ZFR0_EL1
	mrs	x10, S3_0_C0_C7_2		// ID_AA64MMFR2_EL1
	mrs	x11, S3_0_C0_C15_7		// the ID space's last
	mrs	x12, id_aa64isar0_el1		// kwemu's: the features enabled
	CHECK	"fixed"

	// ---- CNTVCT_EL0: the instructions retired between two reads ----
	// The count itself differs from run to run; what retired between
	// reads does not.
	mrs	x0, cntvct_el0
	nop
	mrs	x1, cntvct_el0		// in the same block
	cbz	xzr, 1f
	nop
1:	mrs	x24, cntvct_el0		// past a branch within the block, homeless
	b	2f
	nop
2:	mrs	x2, cntvct_el0		// in another block
	mov	x16, #4
3:	mrs	x3, cntvct_el0		// in a loop
	subs	x16, x16, #1
	b.ne	3b
	mrs	x26, cntvct_el0
	sub	x1, x1, x0
	sub	x24, x24, x0
	sub	x2, x2, x0
	sub	x3, x3, x0
	sub	x26, x26, x0
	mov	x0, #0
	CHECK	"counter"

	// ---- FPCR and FPSR by MRS and MSR: only the bits kwemu keeps ----
	mrs	x19, fpcr
	mrs	x20, fpsr
	mov	x0, #-1
	msr	fpcr, x0
	mrs	x1, fpcr
	msr	fpsr, x0
	mrs	x2, fpsr
	movz	x26, #0x00c0, lsl #16	// RMode = RZ, a spilled register
	msr	fpcr, x26
	mrs	x24, fpcr		// into a spilled register
	movz	x3, #0x9f
	movk	x3, #0x0800, lsl #16
	msr	fpsr, x3
	mrs	x4, fpsr
	msr	fpcr, x19
	msr	fpsr, x20
	mrs	x5, fpcr
	mrs	x6, fpsr
	CHECK	"fpcr-fpsr"
