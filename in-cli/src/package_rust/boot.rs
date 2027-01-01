//! Link freestanding objects without a host CRT, libc or implicit libraries.
use super::*;
use crate::native_emit::{object::x86_object_bytes, x86_64_lower::X86_64CompileResult};
use std::collections::HashMap;

impl RustPackage {
    pub fn resolve_boot(source: &Path) -> Result<Option<Self>, String> {
        let Some(root) = discover_package_root(source) else {
            return Ok(None);
        };
        let manifest = load_package_manifest(&root.manifest_path)?;
        let package = Self::from_manifest(root, manifest)?;
        let has_cpp = package
            .manifest
            .dependencies
            .values()
            .any(|dep| dep.kind.as_deref() == Some("cpp"));
        Ok((has_cpp || !package.crates.is_empty()).then_some(package))
    }

    /// Link the kernel of a boot image with the crates of the package. The
    /// kernel is left with each call to a checked export named after its
    /// bridge, as `link_freestanding` describes.
    pub fn link_boot(
        &self,
        kernel: &mut X86_64CompileResult,
        table_size: usize,
        module: &UnifiedModule,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let declarations = extern_declarations(module);
        let names = program_names(module);
        self.link_freestanding(kernel, None, table_size, &declarations, &names)
    }

    pub(crate) fn link_sci(
        &self,
        image: &mut X86_64CompileResult,
        declarations: &[ExternDeclaration],
        names: &BTreeSet<String>,
    ) -> Result<(), String> {
        let base = image.codegen_base;
        if !base.is_multiple_of(16) {
            return Err("SCI package code requires a 16-byte aligned base".into());
        }
        let (code, data) = self.link_freestanding(image, Some(base), 0, declarations, names)?;
        image.code = code;
        image.data = data;
        Ok(())
    }

    /// Link the program in `image` with the crates of the package. A call to
    /// an export that rustc checked is named after its bridge, so that the
    /// linker binds it to the item rustc checked and not to whichever item
    /// owns the raw name. `names` are those of the program, which a bridge
    /// must not take. A boot image reserves `table_size` bytes after its
    /// text for its export table. An SCI image is linked to load at
    /// `sci_base`. Its calls that the archive does not satisfy are no
    /// references of its object, so that the linker leaves them as
    /// placeholders for its loader, and the image keeps them as its calls.
    /// A function that the Rust code of a crate calls and that no library
    /// of the build defines is imported through a stub of the program that
    /// calls it, when the program declares it and counts as many arguments as
    /// the crate declares.
    fn link_freestanding(
        &self,
        image: &mut X86_64CompileResult,
        sci_base: Option<u64>,
        table_size: usize,
        declarations: &[ExternDeclaration],
        names: &BTreeSet<String>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let requested = requested(image);
        let dir = self.location.root.join(if sci_base.is_some() {
            ".build/sci"
        } else {
            ".build/boot"
        });
        let io = |err: std::io::Error| format!("link package in {}: {err}", dir.display());
        fs::create_dir_all(&dir).map_err(io)?;
        let lock = self.lock_build(&dir)?;
        let run = |cmd: &mut Command| -> Result<Vec<u8>, String> {
            let output = cmd
                .current_dir(&dir)
                .stdin(lock.try_clone().map_err(io)?)
                .output()
                .map_err(|err| format!("run {:?}: {err}", cmd.get_program()))?;
            if !output.status.success() {
                return Err(format!(
                    "freestanding {BOOT_TARGET} {:?} failed: {}",
                    cmd.get_program(),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Ok(output.stdout)
        };
        let binutils = |tool: &str| {
            let mut command = if cfg!(target_os = "macos") {
                Command::new(format!("x86_64-linux-gnu-{tool}"))
            } else {
                Command::new(tool)
            };
            // Its listings are read. They are in English under this locale.
            command.env("LC_ALL", "C");
            command
        };
        let text = sci_base.unwrap_or(0x101100);
        let data_floor = if sci_base.is_some() { 0 } else { 0x200000 };
        fs::write(dir.join("boot.ld"), include_str!("boot.ld")).map_err(io)?;
        // Links `kernel.o` with `inputs`, which follow it in one group.
        let linker = |inputs: &[std::ffi::OsString]| {
            let mut ld = binutils("ld");
            ld.arg(format!("--defsym=__in_text_base={text}"))
                .arg(format!("--defsym=__in_data_floor={data_floor}"))
                .args([
                    "-m",
                    "elf_x86_64",
                    "-static",
                    "--gc-sections",
                    "--orphan-handling=error",
                    "-T",
                    "boot.ld",
                    "-o",
                    "kernel.elf",
                ])
                .arg(format!("--defsym=table_size={table_size}"))
                // The report of a link that fails reaches the user. The linker
                // names a symbol in it under the name that a person reads,
                // `operator new(unsigned long)` and not `_Znwm`. The imports of
                // an image come from the relocations of its objects, which no
                // report of the linker changes.
                .args(["kernel.o", "--start-group"])
                .args(inputs)
                .arg("--end-group");
            ld
        };
        let mut inputs: Vec<std::ffi::OsString> = Vec::new();
        let mut symbols = std::collections::HashSet::new();
        let mut definitions: HashMap<String, usize> = HashMap::new();
        let mut bridges: BTreeMap<String, String> = BTreeMap::new();
        let mut providers = Vec::new();
        // The messages of the last Cargo run. They name the root file of
        // each library that it built.
        let mut cargo: Vec<u8> = Vec::new();
        if !self.crates.is_empty() {
            let library =
                self.checked_library(&lock, &dir, BOOT_TARGET, true, declarations, names)?;
            let LinkedLibrary {
                archive,
                messages: built,
                bridges: named,
                providers: named_providers,
            } = library;
            cargo = built;
            // GNU binutils reads the ELF archive on every host. It lists the
            // library as the last Cargo run left it, bridges included, once
            // for each member that defines a symbol.
            let listed = run(binutils("nm")
                .args(["-A", "-g", "--defined-only", "-P"])
                .arg(&archive))?;
            definitions = symbols_of(&String::from_utf8_lossy(&listed));
            symbols = definitions.keys().cloned().collect();
            inputs.push(archive.into_os_string());
            bridges = named;
            providers = named_providers;
            for name in image
                .extern_calls
                .iter_mut()
                .map(|(name, _)| name)
                .chain(image.externs.iter_mut())
            {
                if let Some(bridge) = bridges.get(name) {
                    *name = bridge.clone();
                }
            }
            for bridge in bridges.values() {
                if !symbols.contains(bridge) {
                    return Err(format!(
                        "the Rust library of `{}` defines no `{bridge}`, the bridge to an export it checked",
                        self.manifest.name
                    ));
                }
            }
        }
        // A call to an export of the archive needs a declaration that states
        // its signature. Refuse before the calls of the program are relocated.
        for name in &requested {
            let declared = declarations
                .iter()
                .any(|declaration| declaration.name == *name);
            if symbols.contains(name) && !declared {
                return Err(format!(
                    "Rust export `{name}` is called without a declaration that states its parameters and return"
                ));
            }
            // A call to a symbol that no bridge serves goes to its raw name.
            // Two packages that define it are refused and both are named, and
            // one is reported.
            if declared {
                self.unchecked(name, &bridges, &providers, Some(&symbols))?;
            }
            // A raw name that two members define matches no declaration that
            // can be checked, and the linker would choose between the two.
            // One of them may belong to no package of the build, so an owner
            // that was found does not settle it.
            if definitions.get(name).is_some_and(|count| *count > 1) && !bridges.contains_key(name)
            {
                return Err(format!(
                    "Rust export `{name}` is defined {} times in the archive and no dependency states it at its root; a binding cannot choose between them",
                    definitions[name]
                ));
            }
        }

        // The loader supplies the calls that the archive does not. They stay
        // E8 placeholders in the text and are no references of the object, so
        // that the linker does not look for them. A boot image has no loader
        // and keeps every call in its object.
        let mut loader: Vec<(String, u32)> = Vec::new();
        let mut imports: Vec<String> = Vec::new();
        if sci_base.is_some() {
            loader = image
                .extern_calls
                .extract_if(.., |(name, _)| !symbols.contains(name))
                .collect();
            imports = image
                .externs
                .extract_if(.., |name| !symbols.contains(name))
                .collect();
        }
        let mut object_symbols = image.exports.clone();
        fs::write(
            dir.join("kernel.o"),
            x86_object_bytes(image, &object_symbols, true)?,
        )
        .map_err(io)?;
        for (index, (name, dep)) in self.manifest.dependencies.iter().enumerate() {
            if sci_base.is_some() || dep.kind.as_deref() != Some("cpp") {
                continue;
            }
            let source = dep
                .source
                .as_deref()
                .and_then(|s| s.strip_prefix("path:"))
                .ok_or_else(|| format!("C++ dependency `{name}` needs source: path:<file>"))?;
            if dep.rev.is_some() || !dep.build.is_empty() {
                return Err(format!(
                    "C++ dependency `{name}` does not support rev or build options"
                ));
            }
            let path = self
                .location
                .root
                .join(source)
                .canonicalize()
                .map_err(|err| format!("C++ dependency `{name}` at {source}: {err}"))?;
            match path.extension().and_then(|s| s.to_str()) {
                Some("a") => {
                    inputs.push(path.into_os_string());
                }
                Some("cc" | "cpp" | "cxx") => {
                    let object = format!("cpp-{index}.o");
                    run(Command::new("g++")
                        .args([
                            "-std=c++17",
                            "-O2",
                            "-m64",
                            "-mno-red-zone",
                            "-mgeneral-regs-only",
                            "-ffreestanding",
                            "-fno-exceptions",
                            "-fno-rtti",
                            "-fno-stack-protector",
                            "-fno-pic",
                            "-ffunction-sections",
                            "-fdata-sections",
                            "-c",
                            "-o",
                            &object,
                        ])
                        .arg(path))?;
                    inputs.push(object.into());
                }
                _ => {
                    return Err(format!(
                        "C++ dependency `{name}` needs a .cc, .cpp, .cxx or .a file"
                    ));
                }
            }
        }
        if sci_base.is_some() {
            let mut stubs: Vec<(String, u32)> = Vec::new();
            if !self.crates.is_empty() {
                // The Rust code of a crate may call a function that no library
                // of the build defines. A link names each reference that nothing
                // defines once every reachable member is linked. Each name gets
                // a stub at the end of the text of the program that calls its
                // provider. The Rust code then reaches the stub, and the loader
                // binds its call as it binds a call that the program makes.
                if let Err(strict) = run(&mut linker(&inputs)) {
                    // A link that ignores what nothing defines and keeps its
                    // relocations shows what the live code of the image
                    // references and the image does not define. Sections that
                    // nothing reaches are gone from it, and so are their
                    // references. No diagnostic is read. The listing is wide:
                    // a narrow one cuts a name of more than twenty-two
                    // characters to its first seventeen and `[...]`.
                    run(linker(&inputs).args(["--unresolved-symbols=ignore-all", "--emit-relocs"]))?;
                    let listed = run(binutils("readelf").args(["-r", "-W"]).arg("kernel.elf"))?;
                    // The instruction that holds a relocation tells whether it
                    // is a call.
                    let image_text = dir.join("text.bin");
                    run(binutils("objcopy")
                        .args(["-O", "binary", "-j", ".text", "kernel.elf"])
                        .arg(&image_text))?;
                    let code = fs::read(&image_text).map_err(io)?;
                    let (live, other) =
                        live_references(&String::from_utf8_lossy(&listed), &code, text);
                    if live.is_empty() && other.is_empty() {
                        return Err(strict);
                    }
                    // A reference to a name other than in a call is refused,
                    // whichever name comes first.
                    if let Some((name, kinds)) = other.first_key_value() {
                        return Err(format!(
                            "Rust code of `{}` refers to `{name}` with a relocation that is no call ({}); only a call to a function that the program declares can be imported",
                            self.manifest.name,
                            kinds.iter().cloned().collect::<Vec<_>>().join(", ")
                        ));
                    }
                    let report = strict;
                    // The functions that the blocks `extern` of the sources of
                    // the crates declare.
                    let declared: Vec<(String, Option<usize>)> = crate_sources(&cargo)
                        .iter()
                        .flat_map(|source| crate_declarations(source))
                        .map(|declared| (declared.name, declared.parameters))
                        .collect();
                    for name in live.keys() {
                        // The program must declare the function, and that
                        // declaration states its parameters and result.
                        let Some(declaration) = declarations
                            .iter()
                            .find(|declaration| declaration.name == *name)
                        else {
                            return Err(format!(
                                "Rust code of `{}` calls `{name}`, which no library of the build defines; declare it in the program to import it\n{report}",
                                self.manifest.name
                            ));
                        };
                        if !declaration.supported {
                            return Err(format!(
                                "binding `{name}` is called from Rust code and must take Int parameters and return Int or Void to be imported"
                            ));
                        }
                        // A stub moves the arguments that lie on the stack as
                        // the declaration of the program counts them. The code
                        // of the crate passes the arguments that its own
                        // declaration counts, so the two must agree when the
                        // crate states that declaration in its sources.
                        let counts: Vec<Option<usize>> = declared
                            .iter()
                            .filter(|(declared, _)| declared == name)
                            .map(|(_, count)| *count)
                            .collect();
                        if !counts_agree(&counts, declaration.arguments) {
                            let counted = counts.iter().flatten().copied().collect::<Vec<_>>();
                            return Err(format!(
                                "Rust code of `{}` calls `{name}` with {} and the program declares {}; the declaration of the program must count the arguments that the crate declares, since the stub of an import moves the arguments that lie on the stack",
                                self.manifest.name,
                                counted
                                    .iter()
                                    .map(|count| match count {
                                        1 => "1 argument".to_owned(),
                                        count => format!("{count} arguments"),
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" or "),
                                declaration.arguments
                            ));
                        }
                        // The stub keeps the register of the frame and the
                        // alignment of the stack, and calls its provider. The
                        // call is a placeholder for the loader, as a call that
                        // the program makes is, and the import record names
                        // its opcode.
                        let (stub, call) = import_stub(declaration.arguments);
                        let start = image.code.len();
                        let (Ok(start), Ok(call)) = (u32::try_from(start), u32::try_from(call))
                        else {
                            return Err(
                                "the text of an SCI image is too large for a stub of an import"
                                    .to_owned(),
                            );
                        };
                        image.code.extend_from_slice(&stub);
                        let Some(site) = start.checked_add(call) else {
                            return Err(
                                "the text of an SCI image is too large for a stub of an import"
                                    .to_owned(),
                            );
                        };
                        stubs.push((name.clone(), site));
                        object_symbols.push((name.clone(), start));
                    }
                    fs::write(
                        dir.join("kernel.o"),
                        x86_object_bytes(image, &object_symbols, true)?,
                    )
                    .map_err(io)?;
                }
            }
            // The linker bound each call to a name that the archive defines.
            // An image keeps as its imports only the calls and the names that
            // the archive does not define, which its loader binds, with the
            // stubs of the Rust code.
            image.extern_calls = stubs;
            image.extern_calls.extend(loader);
            image.externs = imports;
        }
        run(&mut linker(&inputs))?;
        let section = |name: &str| {
            let file = format!("{name}.bin");
            run(binutils("objcopy").args(["-O", "binary", "-j", name, "kernel.elf", &file]))?;
            fs::read(dir.join(file)).map_err(io)
        };
        let code = section(".text")?;
        let data = section(".data")?;
        self.check_manifest()?;
        Ok((code, data))
    }
}

/// The stub of an import that the Rust code of a crate reaches, with the
/// offset of its call in it. The stub keeps the register of the frame and the
/// alignment of the stack: it pushes that register, calls its provider,
/// restores the stack, pops the register and returns.
///
/// Six integer arguments at most arrive in registers. Each further argument
/// lies on the stack of the caller, where the provider cannot read it once
/// the stub has a frame of its own. The stub copies those arguments into an
/// area of its frame that lies where the provider reads them. It uses only
/// registers that carry no argument, and keeps the one of them that a
/// function must preserve in a slot of its frame.
pub(super) fn import_stub(arguments: usize) -> (Vec<u8>, usize) {
    let stack = u32::try_from(arguments.saturating_sub(6)).unwrap_or(u32::MAX);
    // push rbp; mov rbp, rsp
    let mut stub = vec![0x55, 0x48, 0x89, 0xE5];
    if stack == 0 {
        stub.extend_from_slice(&[0xE8, 0, 0, 0, 0, 0x5D, 0xC3]);
        return (stub, 4);
    }
    // A provider reads its stack arguments from the stack pointer that the
    // call leaves, eight bytes above the return address of its own. The stub
    // puts them there. The size of the area keeps that pointer aligned to
    // sixteen bytes, as a call requires, and leaves a slot above the
    // arguments for a register the stub saves.
    let frame = 8 * stack + 8 + if stack.is_multiple_of(2) { 8 } else { 0 };
    // sub rsp, frame; mov r11, the count of the stack arguments
    stub.extend_from_slice(&[0x48, 0x81, 0xEC]);
    stub.extend_from_slice(&frame.to_le_bytes());
    // mov r11, the count of the stack arguments
    stub.extend_from_slice(&[0x49, 0xC7, 0xC3]);
    stub.extend_from_slice(&stack.to_le_bytes());
    // mov [rbp - 8], rbx: the register that holds each copied value
    stub.extend_from_slice(&[0x48, 0x89, 0x5D, 0xF8]);
    // lea rax, [rbp + 16]: the first stack argument of the caller.
    // lea r10, [rsp]: the first one for the provider.
    stub.extend_from_slice(&[0x48, 0x8D, 0x45, 0x10, 0x4C, 0x8D, 0x14, 0x24]);
    // mov rbx, [rax]; mov [r10], rbx; add rax, 8; add r10, 8; dec r11
    stub.extend_from_slice(&[
        0x48, 0x8B, 0x18, 0x49, 0x89, 0x1A, 0x48, 0x83, 0xC0, 0x08, 0x49, 0x83, 0xC2, 0x08, 0x49,
        0xFF, 0xCB,
    ]);
    // jnz back to the start of the copying: seventeen bytes of loop and two of jump.
    stub.extend_from_slice(&[0x75, 0xED]);
    let call = stub.len();
    stub.extend_from_slice(&[0xE8, 0, 0, 0, 0]);
    // mov rbx, [rbp - 8]; mov rsp, rbp; pop rbp; ret
    stub.extend_from_slice(&[0x48, 0x8B, 0x5D, 0xF8, 0x48, 0x89, 0xEC, 0x5D, 0xC3]);
    (stub, call)
}

/// The references that the linked program keeps to symbols that it does not
/// define, as `readelf -r` lists the relocations of an image that was linked
/// with them. `text` is the section of its code and `base` the address of
/// that section. A symbol that the image defines has an address in its
/// entry. One that nothing defines has none.
///
/// The first map holds the names that are called; the second those that are
/// referred to in any other way. The type of a relocation does not tell the
/// two apart: a call through the table of addresses has the type of a load
/// from it. The instruction does. A call is `call rel32`, which ends in the
/// byte `0xE8`, or a call through the table, which ends in the bytes
/// `0xFF 0x15`, each before the four bytes of the relocation. A compiler may
/// end a function with a jump to another function in the place of calling
/// it; the bytes `0xFF 0x25` end such a jump through the table, and the byte
/// `0xE9` ends such a jump directly, as a compiler that builds without
/// position independent code writes it. A stub answers a jump as it answers
/// a call, since it returns to the caller of the function that jumped. A
/// compiler may also load the address into a register and call or jump
/// through that register: the instruction before the relocation loads from
/// the table into the register, and the one after the relocation calls or
/// jumps through it.
pub(super) fn live_references(
    listed: &str,
    text: &[u8],
    base: u64,
) -> (
    BTreeMap<String, BTreeSet<String>>,
    BTreeMap<String, BTreeSet<String>>,
) {
    let mut calls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut other: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // The width of the columns differs between versions of the tool.
    let hexadecimal =
        |field: &str| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_hexdigit());
    for line in listed.lines() {
        let mut fields = line.split_whitespace();
        let offset = fields.next();
        let _ = fields.next();
        let kind = fields.next();
        let value = fields.next();
        let name = fields.next();
        let (Some(offset), Some(kind), Some(value), Some(name)) = (offset, kind, value, name)
        else {
            continue;
        };
        if !hexadecimal(offset) || !kind.starts_with("R_X86_64_") {
            continue;
        }
        let Ok(at) = u64::from_str_radix(offset, 16) else {
            continue;
        };
        if value.bytes().any(|byte| byte != b'0') {
            continue;
        }
        let index = usize::try_from(at.saturating_sub(base)).ok();
        // The three bytes before the displacement, and what follows it up
        // to the end of the text: a call can be the last instruction of it.
        let called = index
            .and_then(|index| index.checked_sub(3))
            .and_then(|start| text.get(start..))
            .is_some_and(|bytes| bytes.len() >= 7 && holds_a_call(bytes));
        // The eight bytes before the relocation, its displacement and the
        // eight bytes after it, as far as the text reaches.
        let around = index
            .and_then(|index| text.get(index.saturating_sub(8)..(index + 12).min(text.len())))
            .map(|bytes| {
                bytes
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        if called {
            calls
                .entry(name.to_owned())
                .or_default()
                .insert(kind.to_owned());
        } else {
            // The place and the kind name what was refused.
            other
                .entry(name.to_owned())
                .or_default()
                .insert(format!("{kind} at {at:#x}, bytes {around}"));
        }
    }
    (calls, other)
}

/// A dependency that exports a declared name, with the spelling of the C
/// calling convention its export has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Export {
    pub dependency: usize,
    pub abi: &'static str,
}

fn requested(image: &X86_64CompileResult) -> BTreeSet<String> {
    image
        .extern_calls
        .iter()
        .map(|(name, _)| name.clone())
        .chain(image.externs.iter().cloned())
        .collect()
}

/// Whether the four bytes at the fourth place of `bytes` are the
/// displacement of a call. `bytes` starts three bytes before them and runs
/// to the end of the text.
fn holds_a_call(bytes: &[u8]) -> bool {
    let Some([first, opcode, last]) = bytes.get(..3) else {
        return false;
    };
    // call rel32, or a jump rel32 by which a compiler ends a function that
    // calls another one in its place, or a call or a jump through the table
    // of addresses.
    if matches!(*last, 0xE8 | 0xE9) || bytes[1..3] == [0xFF, 0x15] || bytes[1..3] == [0xFF, 0x25] {
        return true;
    }
    // A load of the address into a register: `mov r64, [rip + disp32]` is
    // an optional Rex prefix, the opcode 0x8B and a byte that names the
    // register and the instruction pointer. The byte before the opcode is
    // the prefix when it lies in the range of one.
    if *opcode != 0x8B || last & 0xC7 != 0x05 {
        return false;
    }
    let high = usize::from((first >> 2) & 1) & usize::from((0x40..=0x4F).contains(first));
    let register = usize::from((last >> 3) & 7) | high << 3;
    // A call or a jump through that register follows the displacement. For
    // a register of the low eight it is two bytes, as `FF D0` for `call rax`
    // and `FF E0` for a jump through it. For one of the high eight it begins
    // with the prefix 0x41, as `41 FF D3` for `call r11`. Either can be the
    // last instruction of the text, so the text needs no more bytes after the
    // displacement than the instruction has.
    let prefix: &[u8] = if register < 8 { &[] } else { &[0x41] };
    let call = 0xD0 + (register & 7) as u8;
    let jump = 0xE0 + (register & 7) as u8;
    let Some(after) = bytes.get(7..9 + prefix.len()) else {
        return false;
    };
    after.starts_with(prefix)
        && after[prefix.len()] == 0xFF
        && (after[prefix.len() + 1] == call || after[prefix.len() + 1] == jump)
}

/// A function that a block `extern` of the source of a crate declares. It
/// is linked under its link name when an attribute gives it one, and under
/// its own name otherwise.
///
/// `parameters` is the number of its parameters, or `None` when the function
/// is variadic or the list of its parameters cannot be read.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Declared {
    pub name: String,
    pub parameters: Option<usize>,
}

/// The functions that the blocks `extern` of the text of a crate declare, in
/// the order of their text and under every name that each may be linked
/// under. The toolchain states the signature of a declaration that is
/// private to a crate in no other way than the plain text of the crate.
///
/// The text is read as the compiler reads it. Comments and literals of
/// strings are skipped, and a group counts as a block `extern` only when the
/// word `extern` precedes its brace, so a function that a comment, a string
/// or a trait states is no declaration. A block that a configuration leaves
/// out is read like any other, since the configuration that holds is not
/// known here.
pub(super) fn crate_declarations(source: &str) -> Vec<Declared> {
    let mut found: Vec<Declared> = Vec::new();
    // Whether each group that is open is a block `extern`.
    let mut groups: Vec<bool> = Vec::new();
    // Whether the next brace opens a block `extern`.
    let mut block = false;
    // The link names that the attributes before a function give it, whether
    // one of them holds only under a condition, and `Err` when an attribute
    // of the kind gives a name that cannot be read.
    let mut link_names: Option<Result<(Vec<String>, bool), ()>> = None;
    let mut at = 0;
    while let Some(c) = source.get(at..).and_then(|rest| rest.chars().next()) {
        let start = at;
        at += c.len_utf8();
        // A literal of a string is skipped whole, whatever its prefix.
        if matches!(c, '"' | 'r' | 'b' | 'c')
            && let Some(after) = string_literal(source, start).map(|(_, after)| after)
        {
            at = after;
            continue;
        }
        let rest = |at: usize| source.get(at..).unwrap_or("");
        match c {
            '/' if rest(at).starts_with('/') => at = past_line(source, at + 1),
            '/' if rest(at).starts_with('*') => at = past_comment(source, at + 1),
            '\'' => at = past_quote(source, at),
            '#' if rest(at).starts_with('[') => {
                let end = past_brackets(source, at + 1);
                block = false;
                // The body of the attribute ends before its closing bracket.
                let body = source.get(at + 1..end.saturating_sub(1)).unwrap_or("");
                if groups.last() == Some(&true) {
                    // An attribute that a configuration holds back makes every
                    // name after it conditional.
                    if under_a_condition(body) {
                        link_names = Some(link_names.map_or(Ok((Vec::new(), true)), |given| {
                            given.map(|(names, _)| (names, true))
                        }));
                    } else if let Some(given) = link_names_of(body) {
                        // Every link name of the attributes of a function is kept.
                        link_names = Some(match (given, link_names) {
                            (Ok((names, conditional)), Some(Ok((mut before, was)))) => {
                                before.extend(names);
                                Ok((before, was || conditional))
                            }
                            (given, _) => given,
                        });
                    }
                }
                at = end;
            }
            '{' => {
                groups.push(std::mem::take(&mut block));
                link_names = None;
            }
            '(' | '[' => {
                groups.push(false);
                block = false;
            }
            '}' | ')' | ']' => {
                groups.pop();
                block = false;
            }
            _ if c.is_alphabetic() || c == '_' => {
                let (word, after) = past_word(source, start);
                at = after;
                let name = word.strip_prefix("r#").unwrap_or(word);
                if name == "extern" {
                    block = opens_block(source, at);
                } else if groups.last() == Some(&true) {
                    if name == "fn" {
                        found.extend(function(source, at, &mut link_names));
                    } else if name == "static" || follows_bang(source, at) {
                        // A static or a macro takes no link name to the next
                        // function.
                        link_names = None;
                    }
                }
            }
            // Whitespace and comments lie between `extern` and its brace.
            _ => block &= c.is_whitespace(),
        }
    }
    found
}

/// The function that starts at `at`, after the word `fn` of a block
/// `extern`: its name, optional generic parameters and the list of its
/// parameters. `link_names` holds the link names that the attributes before
/// it gave, and they are used here. It is declared under each of them, and
/// under its own name when a link name holds only under a condition or when
/// there is none. A function whose link name an attribute gives in a form
/// that cannot be read states no declaration.
fn function(
    source: &str,
    at: usize,
    link_names: &mut Option<Result<(Vec<String>, bool), ()>>,
) -> Vec<Declared> {
    let at = past_noise(source, at);
    let (word, at) = past_word(source, at);
    let own = word.strip_prefix("r#").unwrap_or(word);
    let mut at = past_noise(source, at);
    if source.get(at..).is_some_and(|rest| rest.starts_with('<')) {
        at = past_angles(source, at);
        at = past_noise(source, at);
    }
    let parameters = source
        .get(at..)
        .filter(|rest| rest.starts_with('('))
        .and_then(|_| past_parentheses(source, at + 1))
        .and_then(|(list, _)| parameters(&list));
    let (mut names, conditional) = match link_names.take() {
        Some(Ok((given, conditional))) => (given, conditional),
        Some(Err(())) => return Vec::new(),
        None => (Vec::new(), false),
    };
    if (conditional || names.is_empty()) && !own.is_empty() {
        names.push(own.to_owned());
    }
    names
        .into_iter()
        .map(|name| Declared { name, parameters })
        .collect()
}

/// How deep attributes of the kind `cfg_attr` may lie in one another for
/// their link names to be read. Each level costs a frame of the stack, and a
/// file of a crate could hold more levels than the stack holds frames.
const CFG_ATTR_LEVELS: usize = 16;

/// The link names that the body of an attribute gives to a function, and
/// whether one of them holds only under a condition: `Ok` for the name of
/// `#[link_name = "..."]` and for those of `#[cfg_attr(condition, ...)]`, and
/// `Err` when an attribute of either kind gives a name that cannot be read
/// or nests too deeply. `None` for any other attribute.
fn link_names_of(body: &str) -> Option<Result<(Vec<String>, bool), ()>> {
    link_names_below(body, 0)
}

/// `link_names_of` for a body that lies `level` attributes of the kind
/// `cfg_attr` within.
fn link_names_below(body: &str, level: usize) -> Option<Result<(Vec<String>, bool), ()>> {
    let head = body.trim_start();
    if let Some(tail) = head.strip_prefix("cfg_attr") {
        if tail.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            return None;
        }
        // Every attribute that follows the condition may give a link name.
        if level >= CFG_ATTR_LEVELS {
            return Some(Err(()));
        }
        let (mut names, mut unreadable) = (Vec::new(), false);
        for attribute in attributes_under(tail, 0)? {
            match link_names_below(attribute, level + 1) {
                Some(Ok((given, _))) => names.extend(given),
                Some(Err(())) => unreadable = true,
                None => {}
            }
        }
        if unreadable {
            return Some(Err(()));
        }
        return (!names.is_empty()).then_some(Ok((names, true)));
    }
    let head = head.strip_prefix("link_name")?;
    if head.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let mut at = past_noise(head, 0);
    if !head.get(at..).is_some_and(|rest| rest.starts_with('=')) {
        return Some(Err(()));
    }
    at = past_noise(head, at + 1);
    let Some((literal, _)) = string_literal(head, at) else {
        return Some(Err(()));
    };
    // The text of a raw literal is the name as it stands.
    let name = if raw_quote(&head[at..]).is_some() {
        literal.to_owned()
    } else {
        match unquote(literal) {
            Ok(name) => name,
            Err(()) => return Some(Err(())),
        }
    };
    Some(Ok((vec![name], false)))
}

/// The attributes that follow the condition of the `cfg_attr` whose word
/// ends before `at`: each lies between two commas outside every group of its
/// list, or between the last of them and the closing parenthesis of the
/// list. `None` when the list holds no comma or never closes.
fn attributes_under(source: &str, at: usize) -> Option<Vec<&str>> {
    let open = past_noise(source, at);
    if !source.get(open..)?.starts_with('(') {
        return None;
    }
    let (mut depth, mut at) = (0usize, open + 1);
    // Where each attribute after the condition starts.
    let mut starts: Vec<usize> = Vec::new();
    let end;
    loop {
        at = past_noise(source, at);
        let c = source.get(at..).and_then(|rest| rest.chars().next())?;
        at += c.len_utf8();
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' if depth == 0 => {
                end = at - 1;
                break;
            }
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => starts.push(at),
            _ => {
                if let Some((_, after)) = string_literal(source, at - c.len_utf8()) {
                    at = after;
                }
            }
        }
    }
    if starts.is_empty() {
        return None;
    }
    let mut ends = starts[1..].to_vec();
    ends.push(end);
    Some(
        starts
            .into_iter()
            .zip(ends)
            .map(|(from, to)| &source[from..to])
            .collect(),
    )
}

/// The characters of the literal of a string that lies between its quotes.
/// `Err` when it holds an escape that is not known here.
fn unquote(literal: &str) -> Result<String, ()> {
    let mut text = String::with_capacity(literal.len());
    let mut chars = literal.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            text.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => text.push('\n'),
            Some('r') => text.push('\r'),
            Some('t') => text.push('\t'),
            Some('0') => text.push('\0'),
            Some('\\') => text.push('\\'),
            Some('\'') => text.push('\''),
            Some('"') => text.push('"'),
            Some('x') => {
                let digits = chars.by_ref().take(2).collect::<String>();
                let value = u8::from_str_radix(&digits, 16).map_err(|_| ())?;
                text.push(char::from(value));
            }
            Some('u') => {
                if chars.next() != Some('{') {
                    return Err(());
                }
                let digits = chars.by_ref().take_while(|c| *c != '}').collect::<String>();
                let value = u32::from_str_radix(&digits, 16).map_err(|_| ())?;
                text.push(char::from_u32(value).ok_or(())?);
            }
            // A backslash that ends a line lets the whitespace after it.
            Some('\n') => {
                while chars
                    .clone()
                    .next()
                    .is_some_and(|next| next.is_whitespace())
                {
                    chars.next();
                }
            }
            _ => return Err(()),
        }
    }
    Ok(text)
}

/// Whether the brace that follows the word `extern` opens a block `extern`:
/// names of calling conventions may lie between them, as any literal of a
/// string.
fn opens_block(source: &str, at: usize) -> bool {
    let mut at = past_noise(source, at);
    while let Some((_, after)) = string_literal(source, at) {
        at = past_noise(source, after);
    }
    source.get(at..).is_some_and(|rest| rest.starts_with('{'))
}

/// The word that starts at `at`, which is the start of an identifier and may
/// be raw, and the place after it.
fn past_word(source: &str, at: usize) -> (&str, usize) {
    let rest = &source[at..];
    let plain = rest.strip_prefix("r#").unwrap_or(rest);
    let len = plain
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .map(char::len_utf8)
        .sum::<usize>();
    let word = &rest[..rest.len() - plain.len() + len];
    (word, at + word.len())
}

/// The place after the line comment whose second slash ends at `at`.
fn past_line(source: &str, at: usize) -> usize {
    source[at..]
        .find('\n')
        .map_or(source.len(), |to| at + to + 1)
}

/// The place after the block comment that opens at `at`, which follows its
/// `/*`, with the comments nested in it. A comment that never ends runs to
/// the end of the text.
fn past_comment(source: &str, at: usize) -> usize {
    let (mut depth, mut at) = (1usize, at);
    loop {
        let rest = &source[at..];
        let (open, close) = (rest.find("/*"), rest.find("*/"));
        match (open, close) {
            (Some(open), Some(close)) if open < close => {
                depth += 1;
                at += open + 2;
            }
            (_, Some(close)) => {
                depth -= 1;
                at += close + 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => return source.len(),
        }
    }
}

/// The place after the literal of a string that starts at `at`, which
/// follows its opening quote. A backslash escapes the character after it. A
/// literal that never ends runs to the end of the text.
fn past_string(source: &str, at: usize) -> usize {
    let bytes = source.as_bytes();
    let mut at = at;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return (at + 1).min(bytes.len()),
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The place after the character that follows an apostrophe at `at`: a
/// literal of a character, or the name of a lifetime. An apostrophe that
/// nothing follows ends the text.
fn past_quote(source: &str, at: usize) -> usize {
    let mut chars = source.get(at..).unwrap_or("").chars();
    match chars.next() {
        None => at,
        Some('\\') => source[at + 1..]
            .find('\'')
            .map_or(source.len(), |to| at + 1 + to + 1),
        Some(c) if chars.next() == Some('\'') => at + c.len_utf8() + 1,
        Some(c) if c.is_alphanumeric() || c == '_' => {
            at + source[at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .map(char::len_utf8)
                .sum::<usize>()
        }
        Some(c) => at + c.len_utf8(),
    }
}

/// The place after the group of brackets whose opening bracket ends at `at`,
/// with the groups nested in it and its comments and literals skipped. A
/// group that never closes runs to the end of the text.
fn past_brackets(source: &str, at: usize) -> usize {
    let (mut depth, mut at) = (1usize, at);
    loop {
        at = past_noise(source, at);
        let Some(c) = source.get(at..).and_then(|rest| rest.chars().next()) else {
            return at;
        };
        at += c.len_utf8();
        if matches!(c, '"' | 'r' | 'b' | 'c')
            && let Some(after) = string_literal(source, at - c.len_utf8()).map(|(_, after)| after)
        {
            at = after;
            continue;
        }
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            '\'' => at = past_quote(source, at),
            _ => {}
        }
    }
}

/// The place after the generic parameters whose opening bracket is at `at`.
/// An arrow ends no group. A list that never closes runs to the end of the
/// text.
fn past_angles(source: &str, at: usize) -> usize {
    let (mut depth, mut at) = (0i32, at);
    while let Some(to) = source[at..].find(['<', '>']) {
        at += to;
        if source[at..].starts_with('<') {
            depth += 1;
        } else if !source[..at].ends_with('-') {
            depth -= 1;
            if depth == 0 {
                return at + 1;
            }
        }
        at += 1;
    }
    source.len()
}

/// The text between a pair of parentheses, without its comments and
/// whitespace and with a literal of a string as one character, and the place
/// after its closing one. `at` follows the opening one. `None` when the pair
/// never closes.
fn past_parentheses(source: &str, at: usize) -> Option<(String, usize)> {
    let (mut depth, mut list) = (0usize, String::new());
    let mut at = at;
    loop {
        at = past_noise(source, at);
        let c = source.get(at..).and_then(|rest| rest.chars().next())?;
        at += c.len_utf8();
        if matches!(c, '"' | 'r' | 'b' | 'c')
            && let Some((_, after)) = string_literal(source, at - c.len_utf8())
        {
            at = after;
            list.push('x');
            continue;
        }
        if c == ')' {
            if depth == 0 {
                return Some((list, at));
            }
            depth -= 1;
        } else if c == '(' {
            depth += 1;
        } else if c == '\'' {
            at = past_quote(source, at);
            list.push('x');
            continue;
        }
        list.push(c);
    }
}

/// The number of parameters in a list of them that has no comments and no
/// whitespace, or `None` when the function is variadic. A comma ends a
/// parameter only outside the parentheses, the brackets, the braces and the
/// angle brackets of a type, and the operators of an expression of constant
/// generics, which lie inside brackets, end none.
fn parameters(list: &str) -> Option<usize> {
    let (mut count, mut depth, mut angles, mut begun, mut at) = (0, 0usize, 0usize, false, 0usize);
    while at < list.len() {
        let rest = &list[at..];
        if rest.starts_with("...") && depth == 0 && angles == 0 {
            return None;
        }
        let c = rest.chars().next().expect("a character boundary");
        match c {
            ',' if depth == 0 && angles == 0 => {
                count += usize::from(begun);
                begun = false;
                at += 1;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '<' if depth == 0 => angles += 1,
            '>' if depth == 0 && !list[..at].ends_with('-') => angles = angles.saturating_sub(1),
            _ => {}
        }
        begun = true;
        at += c.len_utf8();
    }
    Some(count + usize::from(begun))
}

/// The first place at or after `at` that is neither whitespace nor a
/// comment. A comment that never ends runs to the end of the text.
fn past_noise(source: &str, at: usize) -> usize {
    let mut at = at.min(source.len());
    loop {
        let rest = &source[at..];
        at += rest.len() - rest.trim_start().len();
        let rest = &source[at..];
        if rest.starts_with("//") {
            at = past_line(source, at + 2);
        } else if rest.starts_with("/*") {
            at = past_comment(source, at + 2);
        } else {
            return at;
        }
    }
}

/// The text of a literal of a string that starts at `at` and the place after
/// it, when one starts there: plain, byte, C or raw, with any number of
/// hashes. The text lies between its quotes, with its escapes when it is not
/// raw. A literal that never ends runs to the end of the text.
fn string_literal(source: &str, at: usize) -> Option<(&str, usize)> {
    let rest = source.get(at..)?;
    if let Some(quote) = raw_quote(rest) {
        let hashes = rest[..quote]
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'#')
            .count();
        let start = at + quote + 1;
        let close = format!("\"{}", "#".repeat(hashes));
        let to = source[start..].find(&close)?;
        return Some((&source[start..start + to], start + to + close.len()));
    }
    let tail = ["b", "c"]
        .into_iter()
        .find_map(|prefix| rest.strip_prefix(prefix))
        .unwrap_or(rest);
    if !tail.starts_with('"') {
        return None;
    }
    let start = at + rest.len() - tail.len() + 1;
    let end = past_string(source, start);
    Some((source.get(start..end.saturating_sub(1)).unwrap_or(""), end))
}

/// The place of the opening quote of the literal of a raw string that starts
/// at `text`, when one does: `b`, `c` or nothing, then `r`, any number of
/// hashes and a quote.
fn raw_quote(text: &str) -> Option<usize> {
    let tail = ["br", "cr", "r"]
        .into_iter()
        .find_map(|prefix| text.strip_prefix(prefix))?;
    let hashes = tail.bytes().take_while(|byte| *byte == b'#').count();
    tail.get(hashes..)?
        .starts_with('"')
        .then_some(text.len() - tail.len() + hashes)
}

/// Whether an exclamation mark follows `at`, so that the word before it
/// names a macro.
fn follows_bang(source: &str, at: usize) -> bool {
    source
        .get(past_noise(source, at)..)
        .is_some_and(|rest| rest.starts_with('!'))
}

/// Whether an attribute holds its item back under a condition, as `cfg`,
/// `all` and `any` state it.
fn under_a_condition(body: &str) -> bool {
    ["cfg", "all", "any"].iter().any(|word| {
        body.trim_start()
            .strip_prefix(word)
            .is_some_and(|tail| tail.starts_with('('))
    })
}

/// Whether the declarations of a name in the sources of the crates allow
/// the program to declare `arguments` parameters for its import. They allow
/// it when no declaration of the name is readable, or when at least one
/// readable declaration counts `arguments`. The program is refused only when
/// readable declarations exist and none of them counts them: a crate may
/// declare one name with different counts under different configurations,
/// and the declaration that holds is not known here.
pub(super) fn counts_agree(declared: &[Option<usize>], arguments: usize) -> bool {
    let readable = declared.iter().flatten().collect::<Vec<_>>();
    readable.is_empty() || readable.contains(&&arguments)
}

/// The text of the Rust files below the directory of the root file of each
/// library that the messages of a Cargo run name, except the library that
/// the package generates, which declares no link name. A declaration that a
/// crate states in plain text lies in one of them.
fn crate_sources(messages: &[u8]) -> Vec<String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for line in String::from_utf8_lossy(messages).lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = message["package_id"].as_str() else {
            continue;
        };
        if id.ends_with("#in-package-deps@0.0.0")
            || message["reason"] != "compiler-artifact"
            || message["target"]["kind"]
                .as_array()
                .is_none_or(|kinds| !kinds.iter().any(|kind| kind == "lib"))
        {
            continue;
        }
        let root = message["target"]["src_path"]
            .as_str()
            .and_then(|path| Path::new(path).parent())
            .map(Path::to_path_buf);
        if let Some(root) = root
            && !roots.contains(&root)
        {
            roots.push(root);
        }
    }
    let mut sources = Vec::new();
    for root in &roots {
        rust_files(root, &mut sources);
    }
    sources
}

/// The text of the files of Rust below `dir`. The directory where Cargo
/// builds, the directories whose names begin with a dot and the directories
/// that a link leads to are left out.
fn rust_files(dir: &Path, sources: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if name != "target" && !name.starts_with('.') {
                rust_files(&path, sources);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && let Ok(text) = fs::read_to_string(&path)
        {
            sources.push(text);
        }
    }
}

/// The names that `nm -A -P -g --defined-only` lists for an archive, each
/// with the number of its members that define it. A symbol under its default
/// version, `name@@version`, defines the name without the version: the linker
/// binds a reference to that name. Two such definitions in one member are one
/// provider of the name, and in two members they are two, as the linker would
/// have to choose between them.
pub(super) fn symbols_of(listed: &str) -> HashMap<String, usize> {
    let mut providers: HashMap<String, BTreeSet<String>> = HashMap::new();
    for line in listed.lines() {
        // `archive[member]: name type value`, with a size for most symbols.
        // A member of an archive with spaces in its path is every field up to
        // the one that ends in the colon.
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(member) = fields.iter().position(|field| field.ends_with(':')) else {
            continue;
        };
        let (Some(name), Some(kind)) = (fields.get(member + 1), fields.get(member + 2)) else {
            continue;
        };
        if !matches!(*kind, "T" | "W") {
            continue;
        }
        let plain = name.split_once("@@").map_or(*name, |(plain, _)| plain);
        providers
            .entry(plain.to_owned())
            .or_default()
            .insert(fields[..=member].join(" "));
    }
    providers
        .into_iter()
        .map(|(name, members)| (name, members.len()))
        .collect()
}

/// The code on the first line of a diagnostic block, as `[E0425]`. Only
/// the first line names the error: rustc ends a report with one hint that
/// names the first of several codes.
pub(super) fn code(block: &str) -> &str {
    let line = block.lines().next().unwrap_or("");
    match (line.find('['), line.find(']')) {
        (Some(from), Some(to)) if from < to => &line[from..=to],
        _ => "",
    }
}

/// What rustc says of a refused statement, without its code.
fn complaint(block: &str) -> &str {
    let line = block.lines().next().unwrap_or("");
    match line.find("]: ") {
        Some(at) => &line[at + 3..],
        None => line,
    }
}

/// The blocks of a diagnostic that point at a statement, each with the
/// signature rustc named in it. A block starts with a line `error`.
pub(super) fn refused_blocks<'a>(
    diagnostics: &'a str,
    library: &str,
    prefix: &str,
) -> HashMap<usize, &'a str> {
    let statements = library
        .lines()
        .enumerate()
        .filter(|(_, line)| line.starts_with(prefix))
        .map(|(index, _)| index + 1)
        .collect::<Vec<_>>();
    let mut blocks = HashMap::new();
    let mut start = None;
    let mut offset = 0;
    let record = |blocks: &mut HashMap<usize, &'a str>, from: usize, to: usize| {
        let block = &diagnostics[from..to];
        let Some(at) = block.find("--> lib.rs:") else {
            return;
        };
        let digits: String = block[at + "--> lib.rs:".len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(line) = digits.parse::<usize>()
            && let Some(position) = statements.iter().position(|statement| *statement == line)
        {
            blocks.insert(position, block);
        }
    };
    for line in diagnostics.split_inclusive('\n') {
        if line.trim_start().starts_with("error") {
            if let Some(from) = start.replace(offset) {
                record(&mut blocks, from, offset);
            }
        }
        offset += line.len();
    }
    if let Some(from) = start {
        record(&mut blocks, from, diagnostics.len());
    }
    blocks
}

impl RustPackage {
    /// Build the generated crate as it stands, so that an unchanged program
    /// links a cached archive; ask rustc which dependency exports each name
    /// the program declares; then leave a library with a bridge to each export
    /// and return its archive, the messages of the last Cargo run and the
    /// bridge of each binding, by the name the program declares. A bridge
    /// takes no name of the program, in `names`, and none that the archive
    /// defines, apart from a bridge of the library as it stands.
    pub(super) fn checked_library(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        declarations: &[ExternDeclaration],
        names: &BTreeSet<String>,
    ) -> Result<LinkedLibrary, String> {
        self.check_wrappers(declarations)?;
        let standing = fs::read_to_string(dir.join("lib.rs")).ok();
        let (archive, messages) = match self.build_crates(lock, dir, target, release, None) {
            Ok(built) => built,
            // A binding that an earlier program declared may no longer hold.
            Err(error) if standing.is_some() => self
                .build_crates(lock, dir, target, release, Some(&[]))
                .map_err(|_| error)?,
            Err(error) => return Err(error),
        };
        let exports = self.exports(lock, dir, target, release, declarations)?;
        let mut taken = names.clone();
        if let Some(defined) = fs::File::open(&archive)
            .ok()
            .and_then(|mut file| archive_symbols(&mut file, target.contains("-apple-")))
        {
            // A bridge of the library as it stands may take its name again.
            for name in defined {
                if standing
                    .as_deref()
                    .is_none_or(|lib| !lib.contains(&format!("fn {name}(")))
                {
                    taken.insert(name);
                }
            }
        }
        let stated = declarations
            .iter()
            .zip(&exports)
            .filter_map(|(declaration, export)| {
                export.map(|export| {
                    Stated::new(export.dependency, export.abi, declaration, &mut taken)
                })
            })
            .collect::<Vec<_>>();
        let (archive, messages) = if stated.is_empty() {
            // No binding names an export of a dependency. The library then
            // needs none of the bridges, whatever an earlier program left.
            if standing.as_deref() != Some(self.library(target, &[]).as_str()) {
                self.build_crates(lock, dir, target, release, Some(&[]))?
            } else {
                (archive, messages)
            }
        } else {
            self.build_crates(lock, dir, target, release, Some(&stated))?
        };
        let providers = artifact_symbols(&messages, target.contains("-apple-"));
        Ok(LinkedLibrary {
            archive,
            messages,
            bridges: stated
                .iter()
                .map(|statement| {
                    (
                        statement.declaration.name.clone(),
                        statement.bridge().to_owned(),
                    )
                })
                .collect(),
            providers,
        })
    }

    /// Ask rustc which dependency exports each name the program declares.
    /// A second package with the same dependencies and lock file checks a
    /// library that states every declared name against every dependency.
    /// Checking compiles nothing and leaves the library of the package
    /// untouched, so a second build compiles no Rust.
    ///
    /// rustc stops before it checks any type when a name is missing, so the
    /// first round finds the dependencies that hold each name. The second
    /// states only those. A statement that compiles, or that rustc refuses
    /// only because a panic may cross the export, names an export. One that
    /// rustc refuses for another signature names an export that does not
    /// match its binding. A name that a dependency lacks, or exports with
    /// another calling convention, is not an export of that dependency: the
    /// program may still receive it from elsewhere, as before.
    fn exports(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        declarations: &[ExternDeclaration],
    ) -> Result<Vec<Option<Export>>, String> {
        let mut pairs = Vec::new();
        let mut probes = String::new();
        for (index, _) in self.crates.iter().enumerate() {
            writeln!(probes, "pub extern crate dep{index};").unwrap();
        }
        for (position, declaration) in declarations.iter().enumerate() {
            if declaration.arguments > STATED_PARAMETERS {
                continue;
            }
            for dependency in 0..self.crates.len() {
                writeln!(
                    probes,
                    "{}",
                    Stated::assumed(dependency, declaration).text()
                )
                .unwrap();
                pairs.push((position, dependency));
            }
        }
        let mut exports = vec![None; declarations.len()];
        if pairs.is_empty() {
            return Ok(exports);
        }
        let prefix = "const _:";
        let held = self.checked_probes(lock, dir, target, release, &probes, prefix)?;
        let mut complaints = Vec::new();
        let mut existing = probes
            .lines()
            .take(self.crates.len())
            .collect::<Vec<_>>()
            .join("\n");
        existing.push('\n');
        let mut stated = Vec::new();
        for (position, &(declaration, dependency)) in pairs.iter().enumerate() {
            match held.get(&position) {
                // A private function could export the name, and cannot be checked.
                Some(block) if code(block) == "[E0603]" => complaints.push(format!(
                    "export `{}` of dependency `{}` is private, so its binding cannot be checked",
                    declarations[declaration].name, self.crates[dependency].name
                )),
                // The dependency does not hold this name.
                Some(block) if code(block) == "[E0425]" => {}
                // rustc names the signature of each other in the second round,
                // whether or not the first round got as far as checking types.
                Some(_) | None => {
                    writeln!(
                        existing,
                        "{}",
                        Stated::assumed(dependency, &declarations[declaration]).text()
                    )
                    .unwrap();
                    stated.push((declaration, dependency));
                }
            }
        }
        let refused = if stated.is_empty() {
            HashMap::new()
        } else {
            self.checked_probes(lock, dir, target, release, &existing, prefix)?
        };
        let mut providers: Vec<Vec<Export>> = vec![Vec::new(); declarations.len()];
        for (position, &(declaration, dependency)) in stated.iter().enumerate() {
            let name = &declarations[declaration].name;
            let export = &self.crates[dependency].name;
            let Some(block) = refused.get(&position) else {
                providers[declaration].push(Export {
                    dependency,
                    abi: "C",
                });
                continue;
            };
            match reported_all(block.as_str()).into_iter().next() {
                // rustc names the signature of an export with another
                // convention or of other types than the statement asked for.
                Some(found) if matches!(found.0, "C" | "C-unwind") => {
                    if Stated::assumed(dependency, &declarations[declaration]).fits(found) {
                        providers[declaration].push(Export {
                            dependency,
                            abi: match found.0 {
                                "C" => "C",
                                _ => "C-unwind",
                            },
                        });
                    } else {
                        complaints.push(format!(
                            "export `{name}` of dependency `{export}` does not match its binding: the export is `extern \"{}\" fn({}) -> {}`",
                            found.0, found.1, found.2
                        ));
                    }
                }
                // A function of another calling convention does not export this name.
                Some(_) => {}
                // The bounds of the statement refuse the types of an export
                // before rustc names its signature.
                None if code(block) == "[E0277]" => complaints.push(format!(
                    "export `{name}` of dependency `{export}` does not match its binding: {}",
                    complaint(block)
                )),
                None if code(block) == "[E0603]" => complaints.push(format!(
                    "export `{name}` of dependency `{export}` is private, so its binding cannot be checked"
                )),
                // A statement that rustc refuses for a reason that names no
                // signature leaves the export unchecked.
                None => complaints.push(format!(
                    "export `{name}` of dependency `{export}` cannot be checked: {}",
                    complaint(block)
                )),
            }
        }
        for (declaration, providers) in providers.into_iter().enumerate() {
            if providers.len() > 1 {
                complaints.push(format!(
                    "Rust archive defines `{}` twice: {}; a binding cannot choose between them",
                    declarations[declaration].name,
                    providers
                        .iter()
                        .map(|provider| format!(
                            "dependency `{}`",
                            self.crates[provider.dependency].name
                        ))
                        .collect::<Vec<_>>()
                        .join(" and ")
                ));
            } else if let [export] = providers.as_slice() {
                // A declaration of other types than Int cannot state what it
                // declares, so its export cannot be checked.
                if declarations[declaration].stated().is_none() {
                    complaints.push(format!(
                        "binding `{}` must take Int parameters and return Int or Void to call a function its Rust dependency exports",
                        declarations[declaration].name
                    ));
                }
                exports[declaration] = Some(*export);
            }
        }
        if !complaints.is_empty() {
            return Err(complaints.join("\n"));
        }
        Ok(exports)
    }

    /// Check a library in a second package that has the dependencies and the
    /// lock file of the first, so that it compiles nothing but itself. Returns
    /// the statements rustc refused, each with its diagnostic.
    fn checked_probes(
        &self,
        lock: &File,
        dir: &Path,
        target: &str,
        release: bool,
        probes: &str,
        prefix: &str,
    ) -> Result<HashMap<usize, String>, String> {
        let io = |err: std::io::Error| format!("check the bindings in {}: {err}", dir.display());
        let probe = dir.join("probe");
        fs::create_dir_all(&probe).map_err(io)?;
        // A freestanding target needs the panic handler that the library of
        // the package starts with.
        // The library of the package starts with a panic handler on a
        // freestanding target. Its statements need the helpers that state a
        // binding, which are defined once in the library of the package.
        let library = self.library(target, &[]);
        let header = library
            .find("pub extern crate")
            .map_or(library.as_str(), |at| &library[..at]);
        let helpers = statements();
        let library = [header, helpers.as_str(), probes].concat();
        // The same lock file keeps every dependency at the version the package
        // compiled, so that the check compiles nothing but the probes.
        for (name, text) in [
            ("Cargo.toml", Some(self.cargo_manifest())),
            (
                "Cargo.lock",
                fs::read_to_string(dir.join("Cargo.lock")).ok(),
            ),
            ("lib.rs", Some(library.clone())),
        ] {
            if let Some(text) = text
                && fs::read_to_string(probe.join(name)).ok().as_deref() != Some(text.as_str())
            {
                fs::write(probe.join(name), text).map_err(io)?;
            }
        }
        let mut cargo = Command::new("cargo");
        cargo
            .current_dir(&probe)
            .args(["check", "--lib", "--target", target, "--target-dir"])
            .arg(dir.join("target"));
        if release {
            cargo.arg("--release");
        }
        // A Cargo that runs inside another one must not share its job server.
        for variable in ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"] {
            cargo.env_remove(variable);
        }
        let checked = cargo
            .stdin(lock.try_clone().map_err(io)?)
            .stderr(Stdio::piped())
            .output()
            .map_err(|err| {
                format!(
                    "run Cargo to check the bindings in {}: {err}",
                    dir.display()
                )
            })?;
        if checked.status.success() {
            return Ok(HashMap::new());
        }
        let diagnostics = plain(&String::from_utf8_lossy(&checked.stderr));
        let refused = refused_blocks(&diagnostics, &library, prefix);
        if refused.is_empty() {
            // Nothing points at a statement: Cargo itself did not get that far.
            std::io::stderr()
                .write_all(checked.stderr.as_slice())
                .map_err(io)?;
            return Err(format!(
                "Cargo did not check the bindings of `{}`: {}",
                self.manifest.name, checked.status
            ));
        }
        Ok(refused
            .into_iter()
            .map(|(position, block)| (position, block.to_owned()))
            .collect())
    }
}
