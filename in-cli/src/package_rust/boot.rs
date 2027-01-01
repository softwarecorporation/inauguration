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
                    // The sources of the crates. Each states in plain text
                    // how many arguments its code passes to a function it
                    // calls.
                    let sources = crate_sources(&cargo);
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
                        // the declaration of the program counts them. The
                        // code of the crate passes the arguments that its own
                        // declaration counts, so the two must agree.
                        for count in sources
                            .iter()
                            .flat_map(|source| link_name_parameters(source, name))
                        {
                            match count {
                                Some(count) if count == declaration.arguments => {}
                                Some(count) => {
                                    return Err(format!(
                                        "Rust code of `{}` calls `{name}` with {count} arguments and the program declares {}; the declaration of the program must count the arguments that the crate declares, since the stub of an import moves the arguments that lie on the stack",
                                        self.manifest.name, declaration.arguments
                                    ));
                                }
                                None => {
                                    return Err(format!(
                                        "the declaration of `{name}` in the source of a dependency follows its attribute in a form the compiler cannot read; an import needs a function of an `extern` block in plain text"
                                    ));
                                }
                            }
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

/// The numbers of parameters of the declarations that give a function the
/// link name `name` in the source of a crate. The toolchain states the
/// signature of a declaration that is private to a crate in no other way.
/// Each `#[link_name = "name"]` of the plain text of a source gives one
/// entry: the number of parameters of the function it declares, or `None`
/// when what follows the attribute cannot be read as such a declaration.
pub(super) fn link_name_parameters(source: &str, name: &str) -> Vec<Option<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = source[at..].find("link_name") {
        let start = at + offset;
        at = start + "link_name".len();
        // The attribute that holds it is `#[link_name = "..."]`, at the start
        // of its line or after another attribute or a block. Text that a
        // comment or a string holds is no declaration.
        let Some(head) = start.checked_sub(2).and_then(|at| source.get(at..start)) else {
            continue;
        };
        if head != "#[" || !starts_a_declaration(&source[..start - 2]) {
            continue;
        }
        let Some(after) = past_link_name(source, at, name) else {
            continue;
        };
        found.push(declared_parameters(source, after));
    }
    found
}

/// Whether an attribute that follows `before` starts a declaration: its
/// line holds nothing before the attribute but whitespace, comments that end
/// and the end of another attribute or of a block. An attribute that lies in
/// a comment is no declaration.
fn starts_a_declaration(before: &str) -> bool {
    let line = before
        .rsplit_once('\n')
        .map_or(before, |(_, last)| last)
        .trim_start();
    if line.starts_with("//") {
        return false;
    }
    let Some(plain) = without_comments(line) else {
        return false;
    };
    plain.is_empty() || plain.ends_with(['{', '}', ']', ';'])
}

/// The characters of `line` that are neither whitespace nor comments. `None`
/// when a comment runs to the end of the line, so that what follows the line
/// lies in that comment.
fn without_comments(line: &str) -> Option<String> {
    let mut plain = String::new();
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        if rest.starts_with("/*") && past_block(&rest[2..]).is_none() {
            return None;
        }
        at = past_blank(line, at);
        let Some(c) = line.get(at..)?.chars().next() else {
            break;
        };
        plain.push(c);
        at += c.len_utf8();
    }
    Some(plain)
}

/// The place after the attribute `#[link_name = "name"]` whose name is
/// `name`, when the text at `at` continues it. `None` when the attribute
/// names another function or is not in that form.
fn past_link_name(source: &str, at: usize, name: &str) -> Option<usize> {
    let mut at = past_blank(source, at);
    if !source.get(at..)?.starts_with('=') {
        return None;
    }
    at = past_blank(source, at + 1);
    if !source.get(at..)?.starts_with('"') {
        return None;
    }
    // The closing quote, past the characters that a backslash escapes.
    let mut end = at + 1;
    loop {
        let byte = *source.as_bytes().get(end)?;
        end += 1;
        match byte {
            b'\\' => end += 1,
            b'"' => break,
            _ => {}
        }
    }
    if &source[at + 1..end - 1] != name {
        return None;
    }
    let at = past_blank(source, end);
    (source.get(at..)?.starts_with(']')).then_some(at + 1)
}

/// The number of parameters of the function that the text at `at` declares
/// after an attribute: other attributes, an optional `pub` and an optional
/// `unsafe`, `fn`, a name, optional generic parameters and the list of the
/// parameters. `None` when the text is not a declaration of that form.
fn declared_parameters(source: &str, at: usize) -> Option<usize> {
    let mut at = past_blank(source, at);
    while source.get(at..)?.starts_with("#[") {
        at = past_group(source, at + 1, b'[', b']')?;
        at = past_blank(source, at);
    }
    for word in ["pub", "unsafe"] {
        let after = past_blank(source, at);
        let rest = source.get(after..)?;
        if rest.starts_with(word)
            && !rest[word.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            at = past_blank(source, after + word.len());
        }
    }
    let rest = source.get(at..)?;
    rest.strip_prefix("fn")
        .filter(|rest| rest.starts_with(char::is_whitespace))?;
    let at = past_blank(source, at + 2);
    // The name of the function, which may be a raw identifier.
    let rest = source.get(at..)?;
    let name = rest.strip_prefix("r#").unwrap_or(rest);
    let len = name
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(name.len());
    let mut at = past_blank(source, at + rest.len() - name.len() + len);
    if source.get(at..)?.starts_with('<') {
        at = past_angles(source, at)?;
        at = past_blank(source, at);
    }
    let end = past_group(source, at, b'(', b')')?;
    Some(parameters(&source[at + 1..end - 1]))
}

/// The first place at or after `at` that is neither whitespace nor a
/// comment. A comment that never ends runs to the end of the text.
fn past_blank(source: &str, at: usize) -> usize {
    let mut at = at.min(source.len());
    loop {
        let rest = &source[at..];
        at += rest.len() - rest.trim_start().len();
        let rest = &source[at..];
        if let Some(line) = rest.strip_prefix("//") {
            at += line.find('\n').unwrap_or(line.len());
        } else if let Some(body) = rest.strip_prefix("/*") {
            at += 2 + past_block(body).unwrap_or(body.len());
        } else {
            return at;
        }
    }
}

/// The length of the body of a block comment, which starts after its `/*`,
/// with the comments nested in it. `None` when the comment never ends.
fn past_block(body: &str) -> Option<usize> {
    let (mut depth, mut at) = (1usize, 0usize);
    loop {
        let rest = &body[at..];
        let close = rest.find("*/")?;
        match rest.find("/*").filter(|open| *open < close) {
            Some(open) => {
                depth += 1;
                at += open + 2;
            }
            None => {
                depth -= 1;
                at += close + 2;
                if depth == 0 {
                    return Some(at);
                }
            }
        }
    }
}

/// The place after the group that opens at `at`, with the groups of its
/// kind that are nested in it and its comments left out. `None` when the
/// group never closes.
fn past_group(source: &str, at: usize, open: u8, close: u8) -> Option<usize> {
    let (mut depth, mut at) = (0i32, at);
    loop {
        at += source
            .get(at..)?
            .find(|c: char| c == open as char || c == close as char || c == '/')?;
        if source[at..].starts_with("//") || source[at..].starts_with("/*") {
            at = past_blank(source, at);
            continue;
        }
        if source[at..].starts_with(open as char) {
            depth += 1;
        } else if source[at..].starts_with(close as char) {
            depth -= 1;
        }
        at += 1;
        if depth == 0 {
            return Some(at);
        }
    }
}

/// The place after the generic parameters that open at `at`. An arrow ends
/// no group. `None` when they never close.
fn past_angles(source: &str, at: usize) -> Option<usize> {
    let (mut depth, mut at) = (0i32, at);
    while let Some(to) = source[at..].find(['<', '>']) {
        at += to;
        if source[at..].starts_with('<') {
            depth += 1;
        } else if !source[..at].ends_with('-') {
            depth -= 1;
            if depth == 0 {
                return Some(at + 1);
            }
        }
        at += 1;
    }
    None
}

/// The number of parameters in the text between the parentheses of a
/// declaration. A comma ends a parameter only outside the parentheses, the
/// brackets, the braces and the angle brackets of a type, and outside
/// comments.
fn parameters(list: &str) -> usize {
    let (mut count, mut depth, mut angles, mut begun) = (0usize, 0usize, 0usize, false);
    let mut at = 0;
    while at < list.len() {
        if list[at..].starts_with("//") || list[at..].starts_with("/*") {
            at = past_blank(list, at);
            continue;
        }
        let c = list[at..].chars().next().expect("a character boundary");
        match c {
            ',' if depth == 0 && angles == 0 => {
                count += usize::from(begun);
                at += c.len_utf8();
                begun = false;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '<' => angles += 1,
            '>' if !list[..at].ends_with('-') => angles = angles.saturating_sub(1),
            _ => {}
        }
        begun |= !c.is_whitespace();
        at += c.len_utf8();
    }
    count + usize::from(begun)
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
