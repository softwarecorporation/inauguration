use super::*;
use crate::compiler::mir::{
    MirFunction, MirInst, MirModule, MirOp, MirOperand, MirRelocation, RelocKind,
};
use crate::core_ir::Typ;
use crate::jit_runtime::JitRuntime;

#[test]
fn test_emit_jit_basic() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "test_func".to_string(),
            instructions: vec![
                MirInst {
                    op: MirOp::Mov,
                    operands: vec![MirOperand::Reg(0), MirOperand::Imm(42)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(0)],
                    offset: 0,
                },
            ],
            vreg_count: 1,
            frame_size: 0,
            return_type: Some(Typ::Int),
            param_types: vec![],
            var_map: vec![],
            value_types: vec![], // Bypass typed verification
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };

    let result = emit_jit(&module);
    assert!(result.is_ok());
    let (code, functions) = result.unwrap();
    assert!(!code.is_empty());
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].0, "test_func");
}

#[test]
fn test_emit_jit_rodata_error() {
    let module = MirModule {
        functions: vec![],
        rodata: vec![0, 1, 2, 3],
        rodata_relocs: vec![],
    };

    let result = emit_jit(&module);
    assert!(result.is_err());
    assert_eq!(
        result.unwrap_err(),
        "machine MIR AArch64 rodata/relocations are not supported"
    );
}

#[test]
fn test_emit_jit_reloc_error() {
    let module = MirModule {
        functions: vec![],
        rodata: vec![],
        rodata_relocs: vec![MirRelocation {
            symbol: "test".to_string(),
            offset: 0,
            kind: RelocKind::Abs64,
        }],
    };

    let result = emit_jit(&module);
    assert!(result.is_err());
    assert_eq!(
        result.unwrap_err(),
        "machine MIR AArch64 rodata/relocations are not supported"
    );
}

#[test]
fn test_emit_jit_function_with_args_and_call() {
    let module = MirModule {
        functions: vec![
            MirFunction {
                name: "callee".to_string(),
                instructions: vec![MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(0)],
                    offset: 0,
                }],
                vreg_count: 1,
                frame_size: 0,
                return_type: Some(Typ::Int),
                param_types: vec![Typ::Int],
                var_map: vec![],
                value_types: vec![],
                local_types: vec![],
                is_external: false,
            },
            MirFunction {
                name: "caller".to_string(),
                instructions: vec![
                    MirInst {
                        op: MirOp::Mov,
                        operands: vec![MirOperand::Reg(0), MirOperand::Imm(10)],
                        offset: 0,
                    },
                    MirInst {
                        op: MirOp::Call,
                        operands: vec![
                            MirOperand::Global("callee".to_string()),
                            MirOperand::Reg(0),
                        ],
                        offset: 0,
                    },
                    MirInst {
                        op: MirOp::Ret,
                        operands: vec![MirOperand::Reg(0)],
                        offset: 0,
                    },
                ],
                vreg_count: 1,
                frame_size: 0,
                return_type: Some(Typ::Int),
                param_types: vec![],
                var_map: vec![],
                value_types: vec![],
                local_types: vec![],
                is_external: false,
            },
        ],
        rodata: vec![],
        rodata_relocs: vec![],
    };
    let result = super::emit_jit(&module).unwrap();
    assert!(!result.0.is_empty());
    assert_eq!(result.1.len(), 2);
    assert_eq!(result.1[0].0, "callee");
    assert_eq!(result.1[1].0, "caller");
}

#[test]
fn test_emit_jit_function_with_branches() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "branching".to_string(),
            instructions: vec![
                MirInst {
                    op: MirOp::Cmp,
                    operands: vec![MirOperand::Reg(0), MirOperand::Reg(1)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Je,
                    operands: vec![MirOperand::Label("equal".to_string())],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Mov,
                    operands: vec![MirOperand::Reg(0), MirOperand::Imm(0)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(0)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Label("equal".to_string()),
                    operands: vec![],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Mov,
                    operands: vec![MirOperand::Reg(0), MirOperand::Imm(1)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(0)],
                    offset: 0,
                },
            ],
            vreg_count: 2,
            frame_size: 0,
            return_type: Some(Typ::Int),
            param_types: vec![Typ::Int, Typ::Int],
            var_map: vec![],
            value_types: vec![],
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };
    let result = super::emit_jit(&module).unwrap();
    assert!(!result.0.is_empty());
    assert_eq!(result.1.len(), 1);
    assert_eq!(result.1[0].0, "branching");
}

#[test]
fn test_emit_jit_function_with_memory_ops() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "mem_ops".to_string(),
            instructions: vec![
                MirInst {
                    op: MirOp::Store,
                    operands: vec![MirOperand::FrameSlot(0), MirOperand::Reg(0)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Load,
                    operands: vec![MirOperand::Reg(1), MirOperand::FrameSlot(0)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(1)],
                    offset: 0,
                },
            ],
            vreg_count: 2,
            frame_size: 8,
            return_type: Some(Typ::Int),
            param_types: vec![Typ::Int],
            var_map: vec![],
            value_types: vec![],
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };
    let result = super::emit_jit(&module).unwrap();
    assert!(!result.0.is_empty());
    assert_eq!(result.1.len(), 1);
    assert_eq!(result.1[0].0, "mem_ops");
}

#[test]
fn test_emit_jit_function_with_arithmetic() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "arithmetic".to_string(),
            instructions: vec![
                MirInst {
                    op: MirOp::Add,
                    operands: vec![MirOperand::Reg(2), MirOperand::Reg(0), MirOperand::Reg(1)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Sub,
                    operands: vec![MirOperand::Reg(3), MirOperand::Reg(2), MirOperand::Imm(5)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Mul,
                    operands: vec![MirOperand::Reg(4), MirOperand::Reg(3), MirOperand::Reg(0)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(4)],
                    offset: 0,
                },
            ],
            vreg_count: 5,
            frame_size: 0,
            return_type: Some(Typ::Int),
            param_types: vec![Typ::Int, Typ::Int],
            var_map: vec![],
            value_types: vec![],
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };
    let result = super::emit_jit(&module).unwrap();
    assert!(!result.0.is_empty());
    assert_eq!(result.1.len(), 1);
    assert_eq!(result.1[0].0, "arithmetic");
}

#[test]
fn test_emit_jit_function_with_unsupported_params() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "many_params".to_string(),
            instructions: vec![MirInst {
                op: MirOp::Ret,
                operands: vec![MirOperand::Reg(0)],
                offset: 0,
            }],
            vreg_count: 9,
            frame_size: 0,
            return_type: Some(Typ::Int),
            param_types: vec![
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
                Typ::Int,
            ],
            var_map: vec![],
            value_types: vec![],
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };
    let result = super::emit_jit(&module);
    assert!(result.is_err());
    assert_eq!(
        result.unwrap_err(),
        "MIR AArch64 requires scalar parameters/return and at most8 register arguments"
    );
}

#[test]
fn test_emit_jit_loads_into_a_runtime() {
    let module = MirModule {
        functions: vec![MirFunction {
            name: "test_func".to_string(),
            instructions: vec![
                MirInst {
                    op: MirOp::Mov,
                    operands: vec![MirOperand::Reg(0), MirOperand::Imm(42)],
                    offset: 0,
                },
                MirInst {
                    op: MirOp::Ret,
                    operands: vec![MirOperand::Reg(0)],
                    offset: 0,
                },
            ],
            vreg_count: 1,
            frame_size: 0,
            return_type: Some(Typ::Int),
            param_types: vec![],
            var_map: vec![],
            value_types: vec![],
            local_types: vec![],
            is_external: false,
        }],
        rodata: vec![],
        rodata_relocs: vec![],
    };

    let mut runtime = JitRuntime::new();
    load_jit(&module, &mut runtime).expect("emitted code loads into the runtime");
}
