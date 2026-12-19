"""Embeds the list of linked crates in a Rust binary.

The data is the `.dep-v0` section of cargo-auditable
(https://github.com/rust-secure-code/cargo-auditable), so syft, trivy, grype
and osv-scanner read the crates from the released binary. rules_rust cannot
do this itself.

The list comes from the Bazel graph, not from Cargo.lock: it holds exactly the
crates that are linked for the target platform. Procedural macros and build
scripts run at build time only and are left out.
"""

load("@rules_cc//cc:defs.bzl", "cc_library")
load("@rules_rust//rust:rust_common.bzl", "CrateInfo")

_CratesInfo = provider(
    doc = "The crates linked by one target.",
    fields = {
        "direct": "depset of 'name version': the crates a user of this target depends on",
        "graph": "depset of struct(id, deps): every crate below, with its direct dependencies",
    },
)

def _crates_aspect_impl(target, ctx):
    # A build script sits in `deps` too. It has no CrateInfo, and what it
    # depends on does not ship.
    if CrateInfo not in target:
        return []
    below = [
        dep[_CratesInfo]
        for dep in getattr(ctx.rule.attr, "deps", [])
        if _CratesInfo in dep
    ]
    direct = depset(transitive = [b.direct for b in below])
    graph = [b.graph for b in below]

    # crate_universe tags each crate with its name. A crate of this repository
    # has no tag: its dependencies count as those of the root.
    for tag in ctx.rule.attr.tags:
        if tag.startswith("crate-name="):
            crate = "%s %s" % (tag[len("crate-name="):], ctx.rule.attr.version)
            return [_CratesInfo(
                direct = depset([crate]),
                graph = depset(
                    [struct(id = crate, deps = tuple(sorted(direct.to_list())))],
                    transitive = graph,
                ),
            )]
    return [_CratesInfo(direct = direct, graph = depset(transitive = graph))]

_crates_aspect = aspect(
    implementation = _crates_aspect_impl,
    attr_aspects = ["deps"],
)

def _dependency_asm_impl(ctx):
    below = [dep[_CratesInfo] for dep in ctx.attr.deps if _CratesInfo in dep]
    root = "%s %s" % (ctx.attr.crate, ctx.attr.version)
    deps = {c.id: c.deps for c in depset(transitive = [b.graph for b in below]).to_list()}
    deps[root] = depset(transitive = [b.direct for b in below]).to_list()
    index = {crate: i for i, crate in enumerate(sorted(deps))}
    packages = []
    for crate in index:
        name, version = crate.split(" ")
        packages.append({
            "dependencies": sorted([index[d] for d in deps[crate]]),
            "name": name,
            "root": crate == root,
            "source": "local" if crate == root else "crates.io",
            "version": version,
        })
    listing = ctx.actions.declare_file(ctx.label.name + ".json")
    ctx.actions.write(listing, json.encode({"packages": packages}))

    out = ctx.actions.declare_file(ctx.label.name + ".S")
    ctx.actions.run(
        executable = ctx.executable._encode,
        arguments = [listing.path, out.path],
        inputs = [listing],
        outputs = [out],
        mnemonic = "DependencyData",
    )
    return [DefaultInfo(files = depset([out]))]

_dependency_asm = rule(
    implementation = _dependency_asm_impl,
    attrs = {
        "crate": attr.string(mandatory = True),
        "deps": attr.label_list(aspects = [_crates_aspect]),
        "version": attr.string(mandatory = True),
        "_encode": attr.label(
            default = "//tools/auditable:encode",
            executable = True,
            cfg = "exec",
        ),
    },
)

def dependency_data(name, crate, version, deps, **kwargs):
    """A library for the `link_deps` of a rust_binary that carries the crate list.

    Args:
      name: target name.
      crate: name of the root package.
      version: version of the root package.
      deps: the same deps as the rust_binary.
      **kwargs: passed to the cc_library.
    """
    _dependency_asm(
        name = name + "_asm",
        crate = crate,
        version = version,
        deps = deps,
    )
    cc_library(
        name = name,
        srcs = [name + "_asm"],
        # Nothing refers to the data, so the linker would drop it: -u makes
        # its symbol a root.
        linkopts = select({
            "@platforms//os:macos": ["-Wl,-u,_AUDITABLE_VERSION_INFO"],
            "//conditions:default": ["-Wl,--undefined=AUDITABLE_VERSION_INFO"],
        }),
        alwayslink = True,
        **kwargs
    )
