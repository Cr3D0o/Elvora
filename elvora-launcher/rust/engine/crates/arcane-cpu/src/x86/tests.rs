use super::*;
use crate::{CpuError, Memory};

fn decode(bytes: &[u8]) -> Instruction {
    decode_one(bytes, 0x1000).expect("instruction decodes")
}

fn decode_error(bytes: &[u8]) -> DecodeError {
    decode_one(bytes, 0x1000).expect_err("instruction must fail")
}

fn assert_gpr(operand: &Operand, expected: Gpr, width: Width) {
    match operand {
        Operand::Register(RegisterOperand {
            register: Register::Gpr(actual),
            width: actual_width,
        }) => {
            assert_eq!(*actual, expected);
            assert_eq!(*actual_width, width);
        }
        other => panic!("expected GPR {expected:?}, got {other:?}"),
    }
}

fn assert_xmm(operand: &Operand, expected: u8) {
    match operand {
        Operand::Register(RegisterOperand {
            register: Register::Xmm(actual),
            width,
        }) => {
            assert_eq!(*actual, expected);
            assert_eq!(*width, Width::Xmmword);
        }
        other => panic!("expected XMM{expected}, got {other:?}"),
    }
}

fn assert_ymm(operand: &Operand, expected: u8) {
    match operand {
        Operand::Register(RegisterOperand {
            register: Register::Ymm(actual),
            width,
        }) => {
            assert_eq!(*actual, expected);
            assert_eq!(*width, Width::Ymmword);
        }
        other => panic!("expected YMM{expected}, got {other:?}"),
    }
}

fn memory_operand(operand: &Operand) -> MemoryOperand {
    match operand {
        Operand::Memory(memory) => *memory,
        other => panic!("expected memory operand, got {other:?}"),
    }
}

#[test]
fn decodes_register_widths_and_rex() {
    let instruction = decode(&[0x48, 0x89, 0xd8]);
    assert_eq!(instruction.operation, Operation::Mov);
    assert_eq!(instruction.length, 3);
    assert_eq!(instruction.operands.len(), 2);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);
    assert_gpr(instruction.operands.get(1).unwrap(), Gpr::Rbx, Width::Qword);
    assert_eq!(instruction.encoding.rex, Some(0x48));

    let instruction = decode(&[0x66, 0x89, 0xd8]);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Word);
    assert_gpr(instruction.operands.get(1).unwrap(), Gpr::Rbx, Width::Word);
    assert!(instruction.encoding.operand_size_override);

    let instruction = decode(&[0x41, 0x88, 0xe4]);
    assert_eq!(instruction.operation, Operation::Mov);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::R12, Width::Byte);
    assert_gpr(instruction.operands.get(1).unwrap(), Gpr::Rsp, Width::Byte);

    let instruction = decode(&[0x88, 0xe0]);
    match instruction.operands.get(1).unwrap() {
        Operand::Register(RegisterOperand {
            register: Register::HighByte(HighByte::Ah),
            width: Width::Byte,
        }) => {}
        other => panic!("expected AH, got {other:?}"),
    }
}

#[test]
fn rex_r_does_not_change_opcode_groups() {
    let instruction = decode(&[0x44, 0x83, 0xc0, 0x01]);
    assert_eq!(instruction.operation, Operation::Add);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Dword);

    let instruction = decode(&[0x44, 0x8f, 0x00]);
    assert_eq!(instruction.operation, Operation::Pop);
    assert_eq!(instruction.stack, StackEffect::Pop { bytes: 8 });

    let instruction = decode(&[0x44, 0xc6, 0x00, 0x7f]);
    assert_eq!(instruction.operation, Operation::Mov);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::Write
    );

    let instruction = decode(&[0x44, 0xf7, 0xd0]);
    assert_eq!(instruction.operation, Operation::Not);
    assert!(instruction.flags.written.is_empty());

    let instruction = decode(&[0x44, 0xff, 0x30]);
    assert_eq!(instruction.operation, Operation::Push);
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 8 });

    let instruction = decode(&[0x44, 0x0f, 0x95, 0xc0]);
    assert_eq!(instruction.operation, Operation::Setcc(Condition::NotEqual));

    let instruction = decode(&[0x44, 0x0f, 0x1f, 0x00]);
    assert_eq!(instruction.operation, Operation::Nop);
}

#[test]
fn decodes_modrm_sib_and_displacements() {
    let instruction = decode(&[0x48, 0x8b, 0x03]);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);
    let memory = memory_operand(instruction.operands.get(1).unwrap());
    assert_eq!(memory.base, Some(Gpr::Rbx));
    assert_eq!(memory.index, None);
    assert_eq!(memory.scale, 1);
    assert_eq!(memory.displacement, 0);
    assert_eq!(memory.width, Width::Qword);
    assert_eq!(memory.access, MemoryAccess::Read);

    let instruction = decode(&[0x48, 0x03, 0x44, 0x8b, 0x10]);
    assert_eq!(instruction.operation, Operation::Add);
    let memory = memory_operand(instruction.operands.get(1).unwrap());
    assert_eq!(memory.base, Some(Gpr::Rbx));
    assert_eq!(memory.index, Some(Gpr::Rcx));
    assert_eq!(memory.scale, 4);
    assert_eq!(memory.displacement, 0x10);

    let instruction = decode(&[0x48, 0x89, 0x44, 0x24, 0x08]);
    let memory = memory_operand(instruction.operands.get(0).unwrap());
    assert_eq!(memory.base, Some(Gpr::Rsp));
    assert_eq!(memory.index, None);
    assert_eq!(memory.displacement, 8);
    assert_eq!(memory.access, MemoryAccess::Write);

    let instruction = decode(&[0x4c, 0x8b, 0x04, 0x25, 0x78, 0x56, 0x34, 0x12]);
    let memory = memory_operand(instruction.operands.get(1).unwrap());
    assert_eq!(memory.base, None);
    assert_eq!(memory.index, None);
    assert_eq!(memory.displacement, 0x12345678);

    let instruction = decode(&[0x67, 0x48, 0x8b, 0x03]);
    let memory = memory_operand(instruction.operands.get(1).unwrap());
    assert_eq!(memory.address_width, AddressWidth::Bits32);
    assert_eq!(memory.base, Some(Gpr::Rbx));
    assert_eq!(memory.width, Width::Qword);
}

#[test]
fn decodes_rip_relative_addresses() {
    let instruction = decode(&[0x48, 0x8d, 0x05, 0x34, 0x12, 0x00, 0x00]);
    assert_eq!(instruction.operation, Operation::Lea);
    assert_eq!(instruction.length, 7);
    assert_eq!(instruction.next_address(), 0x1007);
    let memory = memory_operand(instruction.operands.get(1).unwrap());
    assert_eq!(memory.base, None);
    assert!(memory.rip_relative);
    assert_eq!(memory.displacement, 0x1234);
    assert_eq!(memory.access, MemoryAccess::None);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);
}

#[test]
fn decodes_immediates_and_accumulator_forms() {
    let instruction = decode(&[0xb8, 0x78, 0x56, 0x34, 0x12]);
    assert_eq!(instruction.operation, Operation::Mov);
    assert_eq!(
        instruction.operands.get(1).unwrap(),
        &Operand::Immediate(Immediate::unsigned(0x12345678, Width::Dword))
    );

    let instruction = decode(&[0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(
        instruction.operands.get(1).unwrap(),
        &Operand::Immediate(Immediate {
            value: 0x0807060504030201,
            width: Width::Qword,
            signed: false,
        })
    );

    let instruction = decode(&[0x48, 0xc7, 0x00, 0xff, 0xff, 0xff, 0xff]);
    let immediate = match instruction.operands.get(1).unwrap() {
        Operand::Immediate(immediate) => *immediate,
        other => panic!("expected immediate, got {other:?}"),
    };
    assert_eq!(immediate.width, Width::Dword);
    assert!(immediate.signed);
    assert_eq!(immediate.as_i64(), -1);

    let instruction = decode(&[0x48, 0x83, 0xc0, 0x01]);
    let immediate = match instruction.operands.get(1).unwrap() {
        Operand::Immediate(immediate) => *immediate,
        other => panic!("expected immediate, got {other:?}"),
    };
    assert_eq!(immediate.as_i64(), 1);
    assert!(immediate.signed);

    let instruction = decode(&[0xa8, 0x80]);
    assert_eq!(instruction.operation, Operation::Test);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Byte);
    assert_eq!(
        instruction.operands.get(1).unwrap(),
        &Operand::Immediate(Immediate::unsigned(0x80, Width::Byte))
    );
}

#[test]
fn decodes_branches_and_control_flow() {
    let instruction = decode(&[0xe8, 0x01, 0x00, 0x00, 0x00]);
    assert_eq!(
        instruction.control,
        ControlFlow::Call {
            target: 0x1006,
            displacement: 1
        }
    );
    assert_eq!(instruction.stack, StackEffect::Call { bytes: 8 });

    assert!(!Condition::Less.flags().contains(FlagSet::ZF));
    assert!(Condition::LessOrEqual.flags().contains(FlagSet::ZF));

    let instruction = decode(&[0x75, 0xfe]);
    assert_eq!(instruction.operation, Operation::Jcc(Condition::NotEqual));
    assert_eq!(
        instruction.control,
        ControlFlow::ConditionalJump {
            condition: Condition::NotEqual,
            target: 0x1000,
            displacement: -2,
        }
    );

    let instruction = decode(&[0x0f, 0x85, 0x01, 0x00, 0x00, 0x00]);
    assert_eq!(
        instruction.control,
        ControlFlow::ConditionalJump {
            condition: Condition::NotEqual,
            target: 0x1007,
            displacement: 1,
        }
    );

    let instruction = decode(&[0xc2, 0x08, 0x00]);
    assert_eq!(instruction.control, ControlFlow::Return { adjust: 8 });
    assert_eq!(
        instruction.stack,
        StackEffect::Return {
            bytes: 8,
            adjust: 8
        }
    );

    let instruction = decode(&[0x66, 0xc3]);
    assert_eq!(
        instruction.stack,
        StackEffect::Return {
            bytes: 2,
            adjust: 0
        }
    );

    let instruction = decode(&[0x66, 0xc2, 0x08, 0x00]);
    assert_eq!(
        instruction.stack,
        StackEffect::Return {
            bytes: 2,
            adjust: 8
        }
    );

    let instruction = decode(&[0x0f, 0x45, 0xc3]);
    assert_eq!(instruction.operation, Operation::Cmov(Condition::NotEqual));
    assert!(instruction.flags.read.contains(FlagSet::ZF));

    let instruction = decode(&[0x0f, 0x95, 0xc0]);
    assert_eq!(instruction.operation, Operation::Setcc(Condition::NotEqual));
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Byte);

    let instruction = decode(&[0x0f, 0x95, 0xc4]);
    match instruction.operands.get(0).unwrap() {
        Operand::Register(RegisterOperand {
            register: Register::HighByte(HighByte::Ah),
            width: Width::Byte,
        }) => {}
        other => panic!("expected AH, got {other:?}"),
    }
}

#[test]
fn decodes_all_condition_codes() {
    for low in 0..16_u8 {
        let instruction = decode(&[0x70 | low, 0x00]);
        assert!(matches!(instruction.operation, Operation::Jcc(_)));
        assert_eq!(
            instruction.control,
            ControlFlow::ConditionalJump {
                condition: Condition::from_low_nibble(low),
                target: 0x1002,
                displacement: 0,
            }
        );

        let instruction = decode(&[0x0f, 0x40 | low, 0xc0]);
        assert!(matches!(instruction.operation, Operation::Cmov(_)));

        let instruction = decode(&[0x0f, 0x90 | low, 0xc0]);
        assert!(matches!(instruction.operation, Operation::Setcc(_)));
    }
}

#[test]
fn decodes_stack_and_group_instructions() {
    let instruction = decode(&[0x50]);
    assert_eq!(instruction.operation, Operation::Push);
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 8 });
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);

    let instruction = decode(&[0x5d]);
    assert_eq!(instruction.operation, Operation::Pop);
    assert_eq!(instruction.stack, StackEffect::Pop { bytes: 8 });
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rbp, Width::Qword);

    let instruction = decode(&[0x6a, 0xff]);
    let immediate = match instruction.operands.get(0).unwrap() {
        Operand::Immediate(immediate) => *immediate,
        other => panic!("expected immediate, got {other:?}"),
    };
    assert_eq!(immediate.as_i64(), -1);
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 8 });

    let instruction = decode(&[0x66, 0x68, 0x34, 0x12]);
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 2 });
    let immediate = match instruction.operands.get(0).unwrap() {
        Operand::Immediate(immediate) => *immediate,
        other => panic!("expected immediate, got {other:?}"),
    };
    assert_eq!(immediate.width, Width::Word);
    assert_eq!(immediate.as_i64(), 0x1234);

    let instruction = decode(&[0x66, 0x6a, 0xff]);
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 2 });

    let instruction = decode(&[0x66, 0x58]);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Word);
    assert_eq!(instruction.stack, StackEffect::Pop { bytes: 2 });

    let instruction = decode(&[0x66, 0xff, 0x30]);
    assert_eq!(instruction.operation, Operation::Push);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).width,
        Width::Word
    );
    assert_eq!(instruction.stack, StackEffect::Push { bytes: 2 });

    let instruction = decode(&[0x48, 0x0f, 0xaf, 0xc3]);
    assert_eq!(instruction.operation, Operation::Imul);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);

    let instruction = decode(&[0x48, 0xf7, 0xe3]);
    assert_eq!(instruction.operation, Operation::Mul);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rbx, Width::Qword);
    assert!(instruction.flags.written.contains(FlagSet::CF));

    let instruction = decode(&[0x48, 0xf7, 0xf3]);
    assert_eq!(instruction.operation, Operation::Div);

    let instruction = decode(&[0x48, 0xd1, 0xe0]);
    assert_eq!(instruction.operation, Operation::Shl);
    assert_eq!(
        instruction.operands.get(1).unwrap(),
        &Operand::Immediate(Immediate::unsigned(1, Width::Byte))
    );

    let instruction = decode(&[0x48, 0xd3, 0xe0]);
    assert_gpr(instruction.operands.get(1).unwrap(), Gpr::Rcx, Width::Byte);

    let error = decode_error(&[0xd1, 0xd0]);
    assert!(error.is_unsupported());

    let instruction = decode(&[0x48, 0x87, 0x18]);
    assert_eq!(instruction.operation, Operation::Xchg);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::ReadWrite
    );

    let instruction = decode(&[0xf0, 0x48, 0x01, 0x18]);
    assert_eq!(instruction.operation, Operation::Add);
    assert!(instruction.encoding.lock);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::ReadWrite
    );

    let instruction = decode(&[0x48, 0x11, 0xd8]);
    assert_eq!(instruction.operation, Operation::Adc);
    assert!(instruction.flags.read.contains(FlagSet::CF));
    assert!(instruction.flags.written.contains(FlagSet::ZF));

    let instruction = decode(&[0x44, 0xf7, 0xe3]);
    assert_eq!(instruction.operation, Operation::Mul);
    assert!(instruction.flags.written.contains(FlagSet::CF));

    let instruction = decode(&[0x44, 0xf7, 0xeb]);
    assert_eq!(instruction.operation, Operation::Imul);
    assert!(instruction.flags.written.contains(FlagSet::CF));

    let instruction = decode(&[0x48, 0xf7, 0xd0]);
    assert_eq!(instruction.operation, Operation::Not);
    assert!(instruction.flags.read.is_empty());
    assert!(instruction.flags.written.is_empty());
    assert!(instruction.flags.undefined.is_empty());

    let instruction = decode(&[0x25, 0x01, 0x00, 0x00, 0x00]);
    assert_eq!(instruction.operation, Operation::And);
    assert!(instruction.flags.written.contains(FlagSet::CF));
    assert!(instruction.flags.undefined.contains(FlagSet::AF));
    assert!(!instruction.flags.written.contains(FlagSet::AF));

    let instruction = decode(&[0xd1, 0xc0]);
    assert_eq!(instruction.operation, Operation::Rol);
    assert!(instruction.flags.written.contains(FlagSet::CF));
    assert!(instruction.flags.undefined.contains(FlagSet::OF));
    assert!(!instruction.flags.written.contains(FlagSet::PF));
    assert!(!instruction.flags.written.contains(FlagSet::ZF));
    assert!(!instruction.flags.written.contains(FlagSet::SF));
}

#[test]
fn decodes_moves_and_bit_operations() {
    let instruction = decode(&[0x0f, 0xb6, 0x03]);
    assert_eq!(instruction.operation, Operation::Movzx);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Dword);
    assert_eq!(
        memory_operand(instruction.operands.get(1).unwrap()).width,
        Width::Byte
    );

    let instruction = decode(&[0x48, 0x0f, 0xbf, 0x03]);
    assert_eq!(instruction.operation, Operation::Movsx);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);
    assert_eq!(
        memory_operand(instruction.operands.get(1).unwrap()).width,
        Width::Word
    );

    let instruction = decode(&[0x48, 0x63, 0xc3]);
    assert_eq!(instruction.operation, Operation::Movsx);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);
    assert_gpr(instruction.operands.get(1).unwrap(), Gpr::Rbx, Width::Dword);

    let instruction = decode(&[0x48, 0x0f, 0x38, 0xf0, 0x03]);
    assert_eq!(instruction.operation, Operation::Movbe);
    assert_eq!(
        memory_operand(instruction.operands.get(1).unwrap()).access,
        MemoryAccess::Read
    );

    let instruction = decode(&[0x48, 0x0f, 0xc8]);
    assert_eq!(instruction.operation, Operation::Bswap);
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Qword);

    let instruction = decode(&[0x0f, 0xbc, 0xc3]);
    assert_eq!(instruction.operation, Operation::Bsf);
    assert!(instruction.flags.written.contains(FlagSet::ZF));
    assert!(instruction.flags.undefined.contains(FlagSet::CF));

    let instruction = decode(&[0xf3, 0x0f, 0xbc, 0xc3]);
    assert_eq!(instruction.operation, Operation::Lzcnt);
    assert!(instruction.flags.written.contains(FlagSet::CF));
    assert!(instruction.flags.written.contains(FlagSet::ZF));
    assert!(instruction.flags.written.contains(FlagSet::OF));

    let instruction = decode(&[0x0f, 0xae, 0xe8]);
    assert_eq!(instruction.operation, Operation::Fence(FenceKind::Load));

    let instruction = decode(&[0x66, 0x0f, 0xae, 0x30]);
    assert_eq!(instruction.operation, Operation::Nop);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::None
    );

    let instruction = decode(&[0x0f, 0x1f, 0x00]);
    assert_eq!(instruction.operation, Operation::Nop);
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::None
    );
}

#[test]
fn decodes_sse_and_avx_moves_and_arithmetic() {
    let instruction = decode(&[0x66, 0x0f, 0x6f, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Movdqa));
    assert_xmm(instruction.operands.get(0).unwrap(), 0);
    assert_xmm(instruction.operands.get(1).unwrap(), 1);

    let instruction = decode(&[0xf3, 0x0f, 0x10, 0x00]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Movss));
    assert_xmm(instruction.operands.get(0).unwrap(), 0);
    assert_eq!(
        memory_operand(instruction.operands.get(1).unwrap()).width,
        Width::Dword
    );

    let instruction = decode(&[0x66, 0x0f, 0x58, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Addpd));

    let instruction = decode(&[0xf2, 0x0f, 0x58, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Addsd));

    let instruction = decode(&[0x66, 0x0f, 0xef, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Pxor));

    let instruction = decode(&[0x66, 0x0f, 0x70, 0xc1, 0x1b]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Pshufd));
    assert_eq!(
        instruction.operands.get(2).unwrap(),
        &Operand::Immediate(Immediate::unsigned(0x1b, Width::Byte))
    );

    let instruction = decode(&[0x66, 0x0f, 0xd7, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Pmovmskb));
    assert_gpr(instruction.operands.get(0).unwrap(), Gpr::Rax, Width::Dword);
    assert_xmm(instruction.operands.get(1).unwrap(), 1);

    let instruction = decode(&[0x66, 0x0f, 0x38, 0x00, 0xc1]);
    assert_eq!(instruction.operation, Operation::Simd(SimdOp::Pshufb));

    let instruction = decode(&[0xc5, 0xf4, 0x58, 0xc2]);
    assert_eq!(instruction.operation, Operation::Vex(VexOp::Vaddps));
    assert_ymm(instruction.operands.get(0).unwrap(), 0);
    assert_ymm(instruction.operands.get(1).unwrap(), 1);
    assert_ymm(instruction.operands.get(2).unwrap(), 2);

    let instruction = decode(&[0xc5, 0xf8, 0x10, 0x00]);
    assert_eq!(instruction.operation, Operation::Vex(VexOp::Vmovups));
    assert_xmm(instruction.operands.get(0).unwrap(), 0);

    let instruction = decode(&[0xc5, 0xf2, 0x10, 0xc2]);
    assert_eq!(instruction.operation, Operation::Vex(VexOp::Vmovss));
    assert_xmm(instruction.operands.get(0).unwrap(), 0);
    assert_xmm(instruction.operands.get(1).unwrap(), 1);
    assert_xmm(instruction.operands.get(2).unwrap(), 2);

    let instruction = decode(&[0xc5, 0xfa, 0x11, 0x00]);
    assert_eq!(instruction.operation, Operation::Vex(VexOp::Vmovss));
    assert_eq!(
        memory_operand(instruction.operands.get(0).unwrap()).access,
        MemoryAccess::Write
    );
    assert_xmm(instruction.operands.get(1).unwrap(), 0);

    let instruction = decode(&[0xc5, 0xf8, 0x77]);
    assert_eq!(instruction.operation, Operation::Vex(VexOp::Vzeroupper));
}

#[test]
fn decodes_supported_family_matrix() {
    let cases: &[(&[u8], Operation)] = &[
        (&[0x0f, 0xc1, 0xd8], Operation::Xadd),
        (&[0x0f, 0xb1, 0xd8], Operation::Cmpxchg),
        (&[0xf3, 0x0f, 0xb8, 0xc3], Operation::Popcnt),
        (&[0xf3, 0x0f, 0xbd, 0xc3], Operation::Tzcnt),
        (&[0x48, 0xf7, 0xfb], Operation::Idiv),
        (&[0x0f, 0xae, 0xf0], Operation::Fence(FenceKind::Full)),
        (&[0x0f, 0xae, 0xf8], Operation::Fence(FenceKind::Store)),
        (&[0x48, 0x0f, 0x38, 0xf1, 0x03], Operation::Movbe),
        (&[0x66, 0x0f, 0x6e, 0xc1], Operation::Simd(SimdOp::Movd)),
        (
            &[0x66, 0x48, 0x0f, 0x6e, 0xc1],
            Operation::Simd(SimdOp::Movq),
        ),
        (&[0xf3, 0x0f, 0x6f, 0xc1], Operation::Simd(SimdOp::Movdqu)),
        (
            &[0xc4, 0xe1, 0x74, 0x58, 0xc2],
            Operation::Vex(VexOp::Vaddps),
        ),
        (&[0xc5, 0xf5, 0xef, 0xc1], Operation::Vex(VexOp::Vpxor)),
        (&[0xc5, 0xf0, 0x54, 0xc2], Operation::Vex(VexOp::Vandps)),
        (&[0xc5, 0xf4, 0x54, 0xc2], Operation::Vex(VexOp::Vandps)),
        (
            &[0xc4, 0xe2, 0x75, 0x00, 0xc2],
            Operation::Vex(VexOp::Vpshufb),
        ),
        (&[0xc5, 0xf9, 0xd7, 0xc1], Operation::Vex(VexOp::Vpmovmskb)),
        (&[0xc5, 0xfd, 0xd7, 0xc1], Operation::Vex(VexOp::Vpmovmskb)),
        (&[0xc5, 0xf8, 0x51, 0xc1], Operation::Vex(VexOp::Vsqrtps)),
        (&[0x0f, 0xa2], Operation::Cpuid),
        (&[0x0f, 0x31], Operation::Rdtsc),
        (&[0xf4], Operation::Hlt),
        (&[0x9c], Operation::Pushfq),
        (&[0x9d], Operation::Popfq),
        (&[0xc9], Operation::Leave),
    ];

    for (bytes, expected) in cases {
        assert_eq!(
            decode(bytes).operation,
            *expected,
            "unexpected operation for {bytes:02x?}"
        );
    }
}

#[test]
fn reports_precise_prefix_and_unsupported_errors() {
    let error = decode_error(&[0x48, 0x89]);
    assert!(error.is_truncated());
    assert_eq!(error.address, 0x1000);
    assert_eq!(error.available, 2);

    let error = decode_error(&[0x66; 15]);
    assert!(matches!(error.kind, DecodeErrorKind::TooLong));

    let mut fifteen = [0x66; 15];
    fifteen[14] = 0x90;
    let instruction = decode_one(&fifteen, 0x1000).expect("15-byte instruction");
    assert_eq!(instruction.length, 15);

    let error = decode_error(&[0xf0, 0x48, 0x01, 0xd8]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Invalid(InvalidEncoding::LockOnRegister)
    );

    let error = decode_error(&[0xf0, 0x48, 0x89, 0x00]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Invalid(InvalidEncoding::LockOnNonLockable)
    );

    let error = decode_error(&[0xd8, 0x00]);
    match error.kind {
        DecodeErrorKind::Unsupported(unsupported) => {
            assert_eq!(unsupported.family, "x87");
        }
        other => panic!("expected x87 unsupported, got {other:?}"),
    }

    let error = decode_error(&[0x62, 0x00]);
    match error.kind {
        DecodeErrorKind::Unsupported(unsupported) => {
            assert_eq!(unsupported.family, "AVX-512/EVEX");
        }
        other => panic!("expected EVEX unsupported, got {other:?}"),
    }

    let error = decode_error(&[0x8f, 0xc8]);
    match error.kind {
        DecodeErrorKind::Unsupported(unsupported) => {
            assert_eq!(unsupported.family, "XOP");
        }
        other => panic!("expected XOP unsupported, got {other:?}"),
    }

    let error = decode_error(&[0xfa]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Privileged(PrivilegedInstruction {
            opcode: 0xfa,
            name: "cli"
        })
    );

    let error = decode_error(&[0x0f, 0x30]);
    assert!(matches!(error.kind, DecodeErrorKind::Privileged(_)));

    let error = decode_error(&[0x66, 0xc9]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x75, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xeb, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xff, 0x10]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xff, 0x20]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x0f, 0x05]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x0f, 0x34]);
    assert!(error.is_unsupported());

    let instruction = decode(&[0x0f, 0x0b]);
    assert_eq!(instruction.operation, Operation::Int3);
    assert_eq!(
        instruction.control,
        ControlFlow::Trap(TrapKind::InvalidOpcode)
    );

    let error = decode_error(&[0x0f, 0x18, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x0f, 0x38, 0x00, 0xc1]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x0f, 0x3a, 0x0f, 0xc1, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xf3, 0x0f, 0x10, 0xc0]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0xf3, 0x0f, 0x28, 0xc0]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xf2, 0x0f, 0x70, 0xc1, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xf3, 0x0f, 0xd7, 0xc1]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0xf3, 0x0f, 0x1f, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0xf2, 0x0f, 0x45, 0xc3]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x0f, 0x85, 0x01, 0x00, 0x00, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x0f, 0x95, 0xc0]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x0f, 0xc8]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x0f, 0xae, 0xe8]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0x9c]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xe8, 0x00, 0x00, 0x00, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x66, 0xe9, 0x00, 0x00, 0x00, 0x00]);
    assert!(error.is_unsupported());

    let error = decode_error(&[0x48, 0xc5, 0xf8, 0x10, 0x00]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Invalid(InvalidEncoding::RexBeforeVex)
    );

    let error = decode_error(&[0xc5, 0xe8, 0x10, 0x00]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Invalid(InvalidEncoding::BadVex)
    );

    let error = decode_error(&[0xc5, 0xf2, 0x11, 0x00]);
    assert_eq!(
        error.kind,
        DecodeErrorKind::Invalid(InvalidEncoding::BadVex)
    );

    let error = decode_error(&[0xf3, 0x48, 0x89, 0xd8]);
    assert!(error.is_unsupported());
}

#[test]
fn sequential_decoder_tracks_boundaries() {
    let code = [0x90, 0x48, 0x89, 0xd8, 0xc3];
    let mut decoder = Decoder::new(&code, 0x2000);
    assert_eq!(decoder.address(), 0x2000);
    assert_eq!(decoder.remaining(), &code);
    assert_eq!(decoder.decode_next().unwrap().length, 1);
    assert_eq!(decoder.address(), 0x2001);
    assert_eq!(decoder.decode_next().unwrap().length, 3);
    assert_eq!(decoder.address(), 0x2004);
    assert_eq!(decoder.decode_next().unwrap().length, 1);
    assert!(decoder.is_empty());
    let error = decoder.decode_next().expect_err("empty decoder");
    assert!(error.is_truncated());
}

struct TestMemory {
    bytes: Vec<u8>,
}

impl TestMemory {
    fn new(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.to_vec(),
        }
    }
}

impl Memory for TestMemory {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let end = address
            .checked_add(out.len() as u64)
            .ok_or(CpuError::Memory {
                rip: address,
                length: out.len(),
            })?;
        if end > self.bytes.len() as u64 {
            return Err(CpuError::Memory {
                rip: address,
                length: out.len(),
            });
        }
        out.copy_from_slice(&self.bytes[address as usize..end as usize]);
        Ok(())
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let end = address
            .checked_add(bytes.len() as u64)
            .ok_or(CpuError::Memory {
                rip: address,
                length: bytes.len(),
            })?;
        if end > self.bytes.len() as u64 {
            return Err(CpuError::Memory {
                rip: address,
                length: bytes.len(),
            });
        }
        self.bytes[address as usize..end as usize].copy_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn decode_at_supplies_bytes_across_a_fetch_boundary() {
    let memory = TestMemory::new(&[0x90]);
    let instruction = decode_at(&memory, 0).expect("nop at a one-byte boundary");
    assert_eq!(instruction.operation, Operation::Nop);

    let memory = TestMemory::new(&[0x48, 0x89, 0xd8]);
    let instruction = decode_at(&memory, 0).expect("mov across a short fetch");
    assert_eq!(instruction.operation, Operation::Mov);
    assert_eq!(instruction.length, 3);

    let memory = TestMemory::new(&[0x48, 0x89]);
    let error = decode_at(&memory, 0).expect_err("truncated memory");
    assert!(matches!(error.kind, DecodeErrorKind::Memory { .. }));
}

#[test]
fn exhaustive_one_and_two_byte_inputs_do_not_panic() {
    for byte in 0..=u8::MAX {
        let code = [byte];
        if let Ok(instruction) = decode_one(&code, 0x1000) {
            assert!(instruction.length as usize <= code.len());
        }
    }

    for word in 0..=u16::MAX {
        let code = word.to_le_bytes();
        if let Ok(instruction) = decode_one(&code, 0x1000) {
            assert!(instruction.length as usize <= code.len());
        }
    }
}

#[test]
fn deterministic_random_inputs_do_not_panic() {
    let mut seed = 0x1234_5678_u64;
    for length in 3..=15 {
        for _ in 0..7_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let mut code = [0_u8; 15];
            for byte in code.iter_mut().take(length) {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                *byte = (seed >> 32) as u8;
            }
            if let Ok(instruction) = decode_one(&code[..length], 0x1000) {
                assert!(instruction.length as usize <= length);
                assert!((instruction.length as usize) <= 15);
            }
        }
    }
}

#[test]
fn wrapping_branch_targets_are_defined() {
    let instruction = decode_one(&[0xeb, 0x01], u64::MAX - 1).expect("short jump");
    assert_eq!(
        instruction.control,
        ControlFlow::Jump {
            target: 1,
            displacement: 1
        }
    );
}

#[test]
#[ignore]
fn benchmark_decoder_throughput() {
    use std::hint::black_box;
    use std::time::Instant;

    let alu = [
        0x48, 0x01, 0xd8, // add rax, rbx
        0x48, 0x83, 0xc0, 0x01, // add rax, 1
        0x48, 0x39, 0xd8, // cmp rax, rbx
        0x48, 0xff, 0xc0, // inc rax
    ];
    let modrm_sib = [
        0x48, 0x8b, 0x44, 0x8b, 0x10, // mov rax, [rbx+rcx*4+0x10]
        0x48, 0x89, 0x44, 0x24, 0x08, // mov [rsp+8], rax
        0x48, 0x8d, 0x05, 0x34, 0x12, 0x00, 0x00, // lea rax, [rip+0x1234]
    ];
    let sse_avx = [
        0x66, 0x0f, 0xef, 0xc1, // pxor xmm0, xmm1
        0xf3, 0x0f, 0x10, 0x00, // movss xmm0, [rax]
        0xc5, 0xf4, 0x58, 0xc2, // vaddps ymm0, ymm1, ymm2
        0xc5, 0xf8, 0x10, 0x00, // vmovups xmm0, [rax]
    ];
    let branches = [
        0x75, 0xfe, // jne -2
        0x0f, 0x85, 0x01, 0x00, 0x00, 0x00, // jne +1
        0xe8, 0x01, 0x00, 0x00, 0x00, // call +1
        0xc3, // ret
    ];
    let mixed = [
        0x48, 0x89, 0xd8, // mov rax, rbx
        0x48, 0x03, 0x44, 0x8b, 0x10, // add rax, [rbx+rcx*4+0x10]
        0x66, 0x0f, 0xef, 0xc1, // pxor xmm0, xmm1
        0xc5, 0xf4, 0x58, 0xc2, // vaddps ymm0, ymm1, ymm2
        0x75, 0xfe, // jne -2
        0xc3, // ret
    ];
    let corpora: [(&str, &[u8], u64); 5] = [
        ("alu", &alu, 4),
        ("modrm_sib", &modrm_sib, 3),
        ("sse_avx", &sse_avx, 4),
        ("branches", &branches, 4),
        ("mixed", &mixed, 6),
    ];
    let passes = 100_000_u64;

    for (name, code, instructions_per_pass) in corpora {
        for _ in 0..2 {
            let mut decoder = Decoder::new(code, 0x1000);
            while !decoder.is_empty() {
                black_box(decoder.decode_next().expect("benchmark corpus decodes"));
            }
        }

        let mut samples = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            for _ in 0..passes {
                let mut decoder = Decoder::new(code, 0x1000);
                while !decoder.is_empty() {
                    black_box(decoder.decode_next().expect("benchmark corpus decodes"));
                }
            }
            samples.push(start.elapsed().as_secs_f64());
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        let median = samples[samples.len() / 2];
        let instructions = passes * instructions_per_pass;
        println!(
            "decoder {name}: {:.2} ns/instruction, {:.2} M instructions/s",
            median / instructions as f64 * 1e9,
            instructions as f64 / median / 1e6
        );
    }
}
