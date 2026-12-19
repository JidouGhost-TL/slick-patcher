"""Shared binary-patch foundation both patchers build on."""

from ._native import (
    apply_hdiff,
    make_hdiff,
    apply_patch,
    edit_apply,
    edit_dry_run,
    make_patch,
    make_standalone,
    plan_files,
    reconstruct,
    sha256_file,
)

__version__ = "0.2.0"

__all__ = [
    "apply_hdiff",
    "make_hdiff",
    "apply_patch",
    "edit_apply",
    "edit_dry_run",
    "make_patch",
    "make_standalone",
    "plan_files",
    "reconstruct",
    "sha256_file",
]
