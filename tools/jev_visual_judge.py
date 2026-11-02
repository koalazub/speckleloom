from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import math
import os
import plistlib
import re
import socket
import ssl
import stat
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass, field
from io import BytesIO
from pathlib import Path
from typing import Any

from PIL import Image, ImageOps, UnidentifiedImageError

MODEL_ID = "jev-1.14.0"
API_HOST = "api.typesafe.ai"
API_PATH = "/v1/systemone"
API_ENDPOINT = f"https://{API_HOST}{API_PATH}"
IMAGE_HEADER = "TypeSafe-Danger-Zone-Images"
SCHEMA_VERSION = 1
RECEIPT_SCHEMA_VERSION = 1
MAX_MANIFEST_BYTES = 1 * 1024 * 1024
MAX_IMAGE_BYTES = 16 * 1024 * 1024
MAX_IMAGES_BYTES = 32 * 1024 * 1024
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_EXPANDED_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_RECEIPT_BYTES = 4 * 1024 * 1024
MAX_CHECKPOINTS = 32
MAX_REQUIREMENTS_PER_CHECKPOINT = 32
MAX_TOTAL_QUESTIONS = 512
MAX_STATE_BYTES = 64 * 1024
MAX_CONTEXT_TOKENS = 65_536
MIN_IMAGE_SIDE = 280
MAX_IMAGE_SIDE = 1_568
MAX_IMAGE_PIXELS = 25_000_000
PASS_THRESHOLD = 0.8
FAIL_THRESHOLD = 0.2
ID_PATTERN = re.compile(r"[A-Za-z][A-Za-z0-9_-]{0,47}\Z")
SHA256_PATTERN = re.compile(r"[0-9a-f]{64}\Z")
SENSITIVE_STATE_KEY = re.compile(
    r"(?:api.?key|auth|credential|password|secret|token|email|address|"
    r"user.?name|home.?dir|file.?path|recording.?path|attachment|research|"
    r"serial|host.?name|private.?key)",
    re.IGNORECASE,
)
EMAIL_PATTERN = re.compile(r"\b[^\s@]+@[^\s@]+\.[^\s@]+\b")
LOCAL_PATH_PATTERN = re.compile(
    r"(?:^|\s)(?:/Users/|/home/|/private/|~/|[A-Za-z]:[\\/])"
)
BEARER_PATTERN = re.compile(r"\bBearer\s+\S+", re.IGNORECASE)
RUBRIC_SPEC = {
    "id": "noul-threshold-0.80-0.20-v1",
    "pass_probability": PASS_THRESHOLD,
    "fail_probability": FAIL_THRESHOLD,
    "uncertainty": "strictly-between-thresholds-is-inconclusive",
    "missing_answer": "inconclusive",
    "authority": "advisory-only",
}


class ManifestError(ValueError):
    pass


class ImageError(ValueError):
    pass


class ServiceProtocolError(ValueError):
    def __init__(self, category: str):
        super().__init__(category)
        self.category = category


class ServiceCallError(RuntimeError):
    def __init__(
        self,
        category: str,
        message: str,
        *,
        status: str,
        http_status: int | None = None,
        response_bytes: int = 0,
        blocked: bool = False,
    ):
        super().__init__(category)
        self.category = category
        self.message = message
        self.status = status
        self.http_status = http_status
        self.response_bytes = response_bytes
        self.blocked = blocked


@dataclass(frozen=True)
class PreparedImage:
    checkpoint_id: str
    original_sha256: str
    prepared_sha256: str
    original_dimensions: tuple[int, int]
    upright_dimensions: tuple[int, int]
    prepared_dimensions: tuple[int, int]
    image_format: str
    data: bytes = field(repr=False)
    source_path: Path = field(repr=False, compare=False)

    def evidence(self) -> dict[str, Any]:
        return {
            "sha256": self.original_sha256,
            "prepared_sha256": self.prepared_sha256,
            "original_dimensions": list(self.original_dimensions),
            "upright_dimensions": list(self.upright_dimensions),
            "prepared_dimensions": list(self.prepared_dimensions),
            "format": self.image_format,
            "prepared_bytes": len(self.data),
        }


@dataclass(frozen=True)
class MultipartRequest:
    payload: dict[str, Any] = field(repr=False)
    body: bytes = field(repr=False)
    content_type: str
    question_map: dict[str, tuple[str, str, bool]]
    expanded_bytes: int


def canonical_json(value: Any) -> bytes:
    try:
        text = json.dumps(
            value,
            ensure_ascii=False,
            allow_nan=False,
            separators=(",", ":"),
            sort_keys=True,
        )
    except (TypeError, ValueError) as error:
        raise ManifestError("JSON value is not serializable") from error
    return text.encode("utf-8")


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def _reject_json_constant(value: str) -> None:
    raise ValueError("non-finite JSON number")


def parse_json_strict(raw: bytes) -> Any:
    try:
        text = raw.decode("utf-8")
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_keys,
            parse_constant=_reject_json_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise ManifestError("invalid or ambiguous JSON") from error


def _require_object(value: Any, location: str) -> dict[str, Any]:
    if type(value) is not dict:
        raise ManifestError(f"{location} must be an object")
    return value


def _require_exact_keys(
    value: dict[str, Any], expected: set[str], location: str
) -> None:
    if set(value) != expected:
        raise ManifestError(f"{location} has an invalid shape")


def _require_text(
    value: Any, location: str, *, maximum: int, allow_empty: bool = False
) -> str:
    if type(value) is not str or len(value) > maximum:
        raise ManifestError(f"{location} must be a bounded string")
    if not allow_empty and not value.strip():
        raise ManifestError(f"{location} must not be empty")
    if "\x00" in value:
        raise ManifestError(f"{location} contains a forbidden control character")
    return value


def _require_digest(value: Any, location: str) -> str:
    if type(value) is not str or SHA256_PATTERN.fullmatch(value) is None:
        raise ManifestError(f"{location} must be a lowercase SHA-256 digest")
    return value


def _require_id(value: Any, location: str) -> str:
    if type(value) is not str or ID_PATTERN.fullmatch(value) is None:
        raise ManifestError(f"{location} is not a valid identifier")
    return value


def _validate_non_private_text(value: str, location: str) -> None:
    if (
        EMAIL_PATTERN.search(value)
        or LOCAL_PATH_PATTERN.search(value)
        or BEARER_PATTERN.search(value)
    ):
        raise ManifestError(f"{location} contains disallowed private text")


def _validate_state_value(value: Any, location: str, depth: int = 0) -> None:
    if depth > 8:
        raise ManifestError("state nesting exceeds the supported bound")
    if value is None or type(value) is bool:
        return
    if type(value) is int:
        if abs(value) > 1_000_000_000:
            raise ManifestError("state integer exceeds the supported bound")
        return
    if type(value) is float:
        if not math.isfinite(value) or abs(value) > 1_000_000_000:
            raise ManifestError("state number is not finite or bounded")
        return
    if type(value) is str:
        text = _require_text(value, location, maximum=2_048, allow_empty=True)
        _validate_non_private_text(text, location)
        return
    if type(value) is list:
        if len(value) > 256:
            raise ManifestError("state array exceeds the supported bound")
        for index, item in enumerate(value):
            _validate_state_value(item, f"{location}[{index}]", depth + 1)
        return
    if type(value) is dict:
        if len(value) > 128:
            raise ManifestError("state object exceeds the supported bound")
        for key, item in value.items():
            if type(key) is not str or not key or len(key) > 64:
                raise ManifestError("state keys must be bounded strings")
            if SENSITIVE_STATE_KEY.search(key):
                raise ManifestError("state contains a disallowed sensitive field")
            _validate_state_value(item, f"{location}.{key}", depth + 1)
        return
    raise ManifestError("state contains an unsupported JSON value")


def validate_manifest_data(value: Any) -> dict[str, Any]:
    manifest = _require_object(value, "manifest")
    _require_exact_keys(
        manifest, {"schema_version", "artifact", "checkpoints"}, "manifest"
    )
    if (
        type(manifest["schema_version"]) is not int
        or manifest["schema_version"] != SCHEMA_VERSION
    ):
        raise ManifestError("unsupported manifest schema version")

    artifact = _require_object(manifest["artifact"], "artifact")
    _require_exact_keys(artifact, {"app_path", "main_sha256"}, "artifact")
    _require_text(artifact["app_path"], "artifact.app_path", maximum=4_096)
    _require_digest(artifact["main_sha256"], "artifact.main_sha256")

    checkpoints = manifest["checkpoints"]
    if (
        type(checkpoints) is not list
        or not checkpoints
        or len(checkpoints) > MAX_CHECKPOINTS
    ):
        raise ManifestError("checkpoints must be a nonempty bounded array")

    checkpoint_ids: set[str] = set()
    total_questions = 0
    for checkpoint_index, item in enumerate(checkpoints):
        location = f"checkpoints[{checkpoint_index}]"
        checkpoint = _require_object(item, location)
        expected_keys = {
            "id",
            "scenario",
            "image_path",
            "image_sha256",
            "theme",
            "viewport",
            "requirements",
            "state",
        }
        _require_exact_keys(checkpoint, expected_keys, location)
        checkpoint_id = _require_id(checkpoint["id"], f"{location}.id")
        if checkpoint_id in checkpoint_ids:
            raise ManifestError("checkpoint identifiers must be unique")
        checkpoint_ids.add(checkpoint_id)
        _require_text(checkpoint["scenario"], f"{location}.scenario", maximum=256)
        _validate_non_private_text(checkpoint["scenario"], f"{location}.scenario")
        _require_text(checkpoint["image_path"], f"{location}.image_path", maximum=4_096)
        _require_digest(checkpoint["image_sha256"], f"{location}.image_sha256")
        _require_text(checkpoint["theme"], f"{location}.theme", maximum=64)
        _validate_non_private_text(checkpoint["theme"], f"{location}.theme")

        viewport = _require_object(checkpoint["viewport"], f"{location}.viewport")
        _require_exact_keys(viewport, {"width", "height"}, f"{location}.viewport")
        for dimension in ("width", "height"):
            number = viewport[dimension]
            if type(number) is not int or number < 1 or number > 16_384:
                raise ManifestError(f"{location}.viewport.{dimension} is out of range")

        state = _require_object(checkpoint["state"], f"{location}.state")
        if state.get("synthetic_only") is not True:
            raise ManifestError("state must explicitly identify synthetic-only context")
        _validate_state_value(state, f"{location}.state")
        if len(canonical_json(state)) > MAX_STATE_BYTES:
            raise ManifestError("state exceeds its byte bound")

        requirements = checkpoint["requirements"]
        if (
            type(requirements) is not list
            or not requirements
            or len(requirements) > MAX_REQUIREMENTS_PER_CHECKPOINT
        ):
            raise ManifestError(
                f"{location}.requirements is not a bounded nonempty array"
            )
        requirement_ids: set[str] = set()
        for requirement_index, requirement_value in enumerate(requirements):
            requirement_location = f"{location}.requirements[{requirement_index}]"
            requirement = _require_object(requirement_value, requirement_location)
            _require_exact_keys(
                requirement,
                {"id", "instructions", "type", "expected"},
                requirement_location,
            )
            requirement_id = _require_id(
                requirement["id"], f"{requirement_location}.id"
            )
            if requirement_id in requirement_ids:
                raise ManifestError(
                    "requirement identifiers must be unique per checkpoint"
                )
            requirement_ids.add(requirement_id)
            instructions = _require_text(
                requirement["instructions"],
                f"{requirement_location}.instructions",
                maximum=2_048,
            )
            _validate_non_private_text(
                instructions, f"{requirement_location}.instructions"
            )
            if requirement["type"] != "noul":
                raise ManifestError("schema version 1 supports only Noul requirements")
            if type(requirement["expected"]) is not bool:
                raise ManifestError("Noul expected values must be booleans")
            total_questions += 1

    if total_questions > MAX_TOTAL_QUESTIONS:
        raise ManifestError("total question count exceeds the supported bound")
    return manifest


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def resolve_main_executable(app_path: str, base_directory: Path) -> tuple[Path, Path]:
    requested_path = Path(app_path).expanduser()
    if not requested_path.is_absolute():
        requested_path = base_directory / requested_path
    try:
        resolved_app = requested_path.resolve(strict=True)
    except OSError as error:
        raise ManifestError("artifact path does not exist") from error

    if resolved_app.is_file():
        executable = resolved_app
    elif resolved_app.is_dir():
        info_path = resolved_app / "Contents" / "Info.plist"
        try:
            if info_path.stat().st_size > 1024 * 1024:
                raise ManifestError("application metadata exceeds its byte bound")
            with info_path.open("rb") as stream:
                metadata = plistlib.load(stream)
        except (OSError, plistlib.InvalidFileException) as error:
            raise ManifestError("application metadata is unavailable") from error
        executable_name = (
            metadata.get("CFBundleExecutable") if type(metadata) is dict else None
        )
        if (
            type(executable_name) is not str
            or not executable_name
            or Path(executable_name).name != executable_name
        ):
            raise ManifestError("application executable identity is invalid")
        executable = resolved_app / "Contents" / "MacOS" / executable_name
        try:
            executable = executable.resolve(strict=True)
        except OSError as error:
            raise ManifestError("application executable is unavailable") from error
        if not executable.is_relative_to(resolved_app):
            raise ManifestError("application executable escapes its bundle")
    else:
        raise ManifestError("artifact path is not a file or application bundle")

    try:
        file_info = executable.stat()
    except OSError as error:
        raise ManifestError("application executable is unavailable") from error
    if not stat.S_ISREG(file_info.st_mode):
        raise ManifestError("application executable is not a regular file")
    return resolved_app, executable


def verify_artifact(artifact: dict[str, Any], base_directory: Path) -> dict[str, Any]:
    resolved_app, executable = resolve_main_executable(
        artifact["app_path"], base_directory
    )
    observed_digest = _sha256_file(executable)
    identity = {
        "app_path": str(resolved_app),
        "main_sha256": artifact["main_sha256"],
        "verified": observed_digest == artifact["main_sha256"],
    }
    if not identity["verified"]:
        identity["observed_main_sha256"] = observed_digest
    return identity


def prepare_image(
    checkpoint_id: str,
    image_path: Path,
    expected_sha256: str,
    allowed_root: Path | tuple[Path, ...],
) -> PreparedImage:
    if image_path.is_symlink():
        raise ImageError("image path must not be a symbolic link")
    try:
        resolved_path = image_path.resolve(strict=True)
        info = resolved_path.stat()
    except OSError as error:
        raise ImageError("image file is unavailable") from error
    allowed_roots = (allowed_root,) if isinstance(allowed_root, Path) else allowed_root
    resolved_roots = []
    for root in allowed_roots:
        try:
            resolved_roots.append(root.resolve(strict=True))
        except OSError:
            continue
    if not any(resolved_path.is_relative_to(root) for root in resolved_roots):
        raise ImageError("image file is outside the test scratch directory")
    if not stat.S_ISREG(info.st_mode) or info.st_size <= 0:
        raise ImageError("image must be a nonempty regular file")
    if info.st_size > MAX_IMAGE_BYTES:
        raise ImageError("source image exceeds the per-image byte bound")
    try:
        original = resolved_path.read_bytes()
    except OSError as error:
        raise ImageError("image file could not be read") from error
    original_digest = hashlib.sha256(original).hexdigest()
    if original_digest != expected_sha256:
        raise ImageError("image SHA-256 does not match the manifest")

    try:
        with Image.open(BytesIO(original)) as source:
            if source.format not in {"PNG", "JPEG"}:
                raise ImageError("image must be PNG or JPEG")
            if getattr(source, "n_frames", 1) != 1:
                raise ImageError("animated images are not supported")
            original_dimensions = source.size
            if (
                min(original_dimensions) < 1
                or max(original_dimensions) > 100_000
                or original_dimensions[0] * original_dimensions[1] > MAX_IMAGE_PIXELS
            ):
                raise ImageError("source image dimensions exceed the decoder bound")
            source.load()
            upright = ImageOps.exif_transpose(source)
            upright_dimensions = upright.size
            if upright_dimensions[0] * upright_dimensions[1] > MAX_IMAGE_PIXELS:
                raise ImageError("oriented image dimensions exceed the decoder bound")
            image_format = "png" if source.format == "PNG" else "jpg"
            has_alpha = "A" in upright.getbands() or "transparency" in upright.info
            mode = "RGBA" if image_format == "png" and has_alpha else "RGB"
            normalized = upright.convert(mode)
            normalized.thumbnail(
                (MAX_IMAGE_SIDE, MAX_IMAGE_SIDE), Image.Resampling.LANCZOS
            )
            target_size = (
                max(MIN_IMAGE_SIDE, normalized.width),
                max(MIN_IMAGE_SIDE, normalized.height),
            )
            if max(target_size) > MAX_IMAGE_SIDE:
                raise ImageError("prepared image dimensions exceed the API limit")
            background = (0, 0, 0, 0) if mode == "RGBA" else (255, 255, 255)
            prepared = Image.new(mode, target_size, background)
            offset = (
                (target_size[0] - normalized.width) // 2,
                (target_size[1] - normalized.height) // 2,
            )
            if mode == "RGBA":
                prepared.alpha_composite(normalized, dest=offset)
            else:
                prepared.paste(normalized, offset)
            output = BytesIO()
            if image_format == "png":
                prepared.save(output, format="PNG", optimize=False, compress_level=6)
            else:
                prepared.save(
                    output,
                    format="JPEG",
                    quality=90,
                    subsampling=0,
                    progressive=False,
                    optimize=False,
                )
    except ImageError:
        raise
    except (OSError, ValueError, UnidentifiedImageError) as error:
        raise ImageError("image could not be decoded and prepared") from error

    data = output.getvalue()
    if len(data) > MAX_IMAGE_BYTES:
        raise ImageError("prepared image exceeds the per-image byte bound")
    if not (
        MIN_IMAGE_SIDE <= prepared.width <= MAX_IMAGE_SIDE
        and MIN_IMAGE_SIDE <= prepared.height <= MAX_IMAGE_SIDE
    ):
        raise ImageError("prepared image dimensions are outside the API limits")
    return PreparedImage(
        checkpoint_id=checkpoint_id,
        original_sha256=original_digest,
        prepared_sha256=hashlib.sha256(data).hexdigest(),
        original_dimensions=original_dimensions,
        upright_dimensions=upright_dimensions,
        prepared_dimensions=prepared.size,
        image_format=image_format,
        data=data,
        source_path=resolved_path,
    )


def _count_reference_in_json_values(value: Any, reference: str) -> int:
    if type(value) is str:
        return value.count(reference)
    if type(value) is list:
        return sum(_count_reference_in_json_values(item, reference) for item in value)
    if type(value) is dict:
        return sum(
            _count_reference_in_json_values(item, reference) for item in value.values()
        )
    return 0


def _multipart_body(
    request_json: bytes, images: list[tuple[str, PreparedImage]]
) -> tuple[bytes, str]:
    boundary = f"jev-{uuid.uuid4().hex}"
    parts = [
        f"--{boundary}\r\n".encode("ascii"),
        b'Content-Disposition: form-data; name="request"\r\n',
        b"Content-Type: application/json\r\n\r\n",
        request_json,
        b"\r\n",
    ]
    for part_name, image in images:
        mime = "image/png" if image.image_format == "png" else "image/jpeg"
        filename = f"{part_name}.{image.image_format}"
        parts.extend(
            [
                f"--{boundary}\r\n".encode("ascii"),
                (
                    f'Content-Disposition: form-data; name="{part_name}"; '
                    f'filename="{filename}"\r\n'
                ).encode("ascii"),
                f"Content-Type: {mime}\r\n\r\n".encode("ascii"),
                image.data,
                b"\r\n",
            ]
        )
    parts.append(f"--{boundary}--\r\n".encode("ascii"))
    return b"".join(parts), f"multipart/form-data; boundary={boundary}"


def build_request(
    manifest: dict[str, Any], prepared_images: list[PreparedImage]
) -> MultipartRequest:
    images_by_checkpoint = {image.checkpoint_id: image for image in prepared_images}
    if len(images_by_checkpoint) != len(prepared_images):
        raise ManifestError("prepared image checkpoint identifiers are duplicated")
    if set(images_by_checkpoint) != {item["id"] for item in manifest["checkpoints"]}:
        raise ManifestError("prepared image coverage does not match the manifest")

    checkpoint_state: dict[str, Any] = {}
    questions: dict[str, Any] = {}
    assets: dict[str, Any] = {}
    image_parts: list[tuple[str, PreparedImage]] = []
    question_map: dict[str, tuple[str, str, bool]] = {}
    references: dict[str, PreparedImage] = {}
    question_index = 0

    for image_index, checkpoint in enumerate(manifest["checkpoints"]):
        checkpoint_id = checkpoint["id"]
        image = images_by_checkpoint[checkpoint_id]
        reference = f"jev-image-{uuid.uuid4().hex}"
        part_name = f"image_{image_index:03d}"
        references[reference] = image
        checkpoint_state[checkpoint_id] = {
            "scenario": checkpoint["scenario"],
            "theme": checkpoint["theme"],
            "viewport": checkpoint["viewport"],
            "context": checkpoint["state"],
            "image": reference,
        }
        assets[reference] = {"type": "image", "part": part_name}
        image_parts.append((part_name, image))
        for requirement in checkpoint["requirements"]:
            question_id = f"q{question_index:04d}"
            question_index += 1
            questions[question_id] = {
                "type": "noul",
                "instructions": (
                    f"Checkpoint {checkpoint_id}. {requirement['instructions']} "
                    f"Inspect only `checkpoints.{checkpoint_id}.image`."
                ),
            }
            question_map[question_id] = (
                checkpoint_id,
                requirement["id"],
                requirement["expected"],
            )

    payload = {
        "model": MODEL_ID,
        "state": {"checkpoints": checkpoint_state},
        "assets": assets,
        "questions": questions,
    }
    if len(questions) > MAX_TOTAL_QUESTIONS:
        raise ManifestError("question count exceeds the request bound")
    for reference, image in references.items():
        occurrences = _count_reference_in_json_values(
            {"state": payload["state"], "questions": payload["questions"]},
            reference,
        )
        if occurrences != 1:
            raise ManifestError("each image reference must occur once in state")
        if assets[reference]["part"] not in {part_name for part_name, _ in image_parts}:
            raise ManifestError("image asset is missing its multipart file part")
        if len(image.data) > MAX_IMAGE_BYTES:
            raise ManifestError("prepared image exceeds the per-image byte bound")

    request_json = canonical_json(payload)
    expanded_bytes = len(request_json)
    for reference, image in references.items():
        expanded_bytes += len(image.data) - len(reference.encode("utf-8"))
    if expanded_bytes > MAX_EXPANDED_BYTES:
        raise ManifestError("expanded request exceeds the documented byte bound")
    if sum(len(image.data) for _, image in image_parts) > MAX_IMAGES_BYTES:
        raise ManifestError("combined images exceed the documented byte bound")
    body, content_type = _multipart_body(request_json, image_parts)
    if len(body) > MAX_REQUEST_BYTES:
        raise ManifestError("multipart request exceeds the documented byte bound")
    return MultipartRequest(
        payload=payload,
        body=body,
        content_type=content_type,
        question_map=question_map,
        expanded_bytes=expanded_bytes,
    )


def validate_model_identity(returned_model: Any) -> str:
    if returned_model != MODEL_ID or type(returned_model) is not str:
        raise ServiceProtocolError("model_identity_mismatch")
    return returned_model


def validate_answer_identities(
    expected_ids: list[str], returned_ids: list[str]
) -> list[str]:
    if len(set(expected_ids)) != len(expected_ids):
        raise ServiceProtocolError("duplicate_request_question_id")
    if len(set(returned_ids)) != len(returned_ids):
        raise ServiceProtocolError("duplicate_answer_question_id")
    unexpected = set(returned_ids) - set(expected_ids)
    if unexpected:
        raise ServiceProtocolError("unexpected_answer_question_id")
    return [
        question_id for question_id in expected_ids if question_id not in returned_ids
    ]


def validate_noul_probability(value: Any) -> float:
    if type(value) not in {int, float} or type(value) is bool:
        raise ServiceProtocolError("invalid_noul_probability")
    probability = float(value)
    if not math.isfinite(probability) or not 0.0 <= probability <= 1.0:
        raise ServiceProtocolError("invalid_noul_probability")
    return probability


def validate_box_answer(value: Any) -> dict[str, Any]:
    answer = value if type(value) is dict else {}
    if set(answer) != {"type", "box", "confidence"} or answer.get("type") != "box":
        raise ServiceProtocolError("invalid_box_answer_shape")
    box = answer["box"] if type(answer["box"]) is dict else {}
    if set(box) != {"top", "bottom", "left", "right"}:
        raise ServiceProtocolError("invalid_box_edges")
    edges = {key: validate_noul_probability(box[key]) for key in box}
    if edges["left"] >= edges["right"] or edges["top"] >= edges["bottom"]:
        raise ServiceProtocolError("invalid_box_geometry")
    confidence = validate_noul_probability(answer["confidence"])
    return {"type": "box", "box": edges, "confidence": confidence}


def parse_service_response(
    raw: bytes, expected_question_ids: list[str], credential: str | None = None
) -> dict[str, Any]:
    if len(raw) > MAX_RESPONSE_BYTES:
        raise ServiceProtocolError("response_too_large")
    if credential and credential.encode("utf-8") in raw:
        raise ServiceProtocolError("response_contains_credential")
    try:
        response = json.loads(
            raw.decode("utf-8"),
            object_pairs_hook=_reject_duplicate_keys,
            parse_constant=_reject_json_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise ServiceProtocolError("invalid_response_json") from error
    if type(response) is not dict or set(response) != {"model", "answers", "usage"}:
        raise ServiceProtocolError("invalid_response_shape")
    model = validate_model_identity(response["model"])
    answers = response["answers"]
    if type(answers) is not dict:
        raise ServiceProtocolError("invalid_answers_shape")
    missing = validate_answer_identities(expected_question_ids, list(answers))
    validated_answers: dict[str, float] = {}
    for question_id, answer_value in answers.items():
        answer = answer_value if type(answer_value) is dict else {}
        if set(answer) != {"type", "noul"} or answer.get("type") != "noul":
            raise ServiceProtocolError("invalid_noul_answer_shape")
        validated_answers[question_id] = validate_noul_probability(answer["noul"])

    usage = response["usage"]
    if type(usage) is not dict or set(usage) != {"input_tokens", "output_tokens"}:
        raise ServiceProtocolError("invalid_usage_shape")
    token_usage: dict[str, int] = {}
    for name in ("input_tokens", "output_tokens"):
        count = usage[name]
        if type(count) is not int or count < 0 or count > MAX_CONTEXT_TOKENS:
            raise ServiceProtocolError("invalid_token_usage")
        token_usage[name] = count
    return {
        "model": model,
        "answers": validated_answers,
        "missing_question_ids": missing,
        "usage": token_usage,
        "raw_response": raw.decode("utf-8"),
        "raw_response_sha256": hashlib.sha256(raw).hexdigest(),
        "raw_response_bytes": len(raw),
    }


def classify_noul(probability: float | None, expected: bool) -> tuple[str, str]:
    if type(expected) is not bool:
        raise ManifestError("Noul expected values must be booleans")
    if probability is None:
        return "inconclusive", "missing_answer"
    value = validate_noul_probability(probability)
    if expected:
        if value >= PASS_THRESHOLD:
            return "pass", "probability_meets_expected_true_threshold"
        if value <= FAIL_THRESHOLD:
            return "fail", "probability_meets_expected_true_failure_threshold"
    else:
        if value <= FAIL_THRESHOLD:
            return "pass", "probability_meets_expected_false_threshold"
        if value >= PASS_THRESHOLD:
            return "fail", "probability_meets_expected_false_failure_threshold"
    return "inconclusive", "probability_is_uncertain"


def _rubric_identity() -> dict[str, Any]:
    return {
        **RUBRIC_SPEC,
        "sha256": hashlib.sha256(canonical_json(RUBRIC_SPEC)).hexdigest(),
    }


def create_receipt(
    manifest: dict[str, Any] | None = None,
    manifest_sha256: str | None = None,
    artifact_identity: dict[str, Any] | None = None,
    prepared_images: list[PreparedImage] | None = None,
) -> dict[str, Any]:
    checkpoints: list[dict[str, Any]] = []
    if manifest is not None:
        prepared = {image.checkpoint_id: image for image in prepared_images or []}
        for checkpoint in manifest["checkpoints"]:
            image = prepared.get(checkpoint["id"])
            requirements = [
                {
                    "id": requirement["id"],
                    "type": "noul",
                    "expected": requirement["expected"],
                    "probability": None,
                    "status": "pending",
                    "reason": None,
                }
                for requirement in checkpoint["requirements"]
            ]
            checkpoints.append(
                {
                    "id": checkpoint["id"],
                    "scenario": checkpoint["scenario"],
                    "theme": checkpoint["theme"],
                    "viewport": checkpoint["viewport"],
                    "image": (
                        image.evidence()
                        if image is not None
                        else {
                            "sha256": checkpoint["image_sha256"],
                            "prepared_sha256": None,
                            "original_dimensions": None,
                            "upright_dimensions": None,
                            "prepared_dimensions": None,
                            "format": None,
                            "prepared_bytes": None,
                        }
                    ),
                    "requirements": requirements,
                    "status": "pending",
                }
            )
    artifact_value = None
    if manifest is not None:
        artifact_value = {
            "app_path": manifest["artifact"]["app_path"],
            "main_sha256": manifest["artifact"]["main_sha256"],
            "verified": bool(artifact_identity and artifact_identity.get("verified")),
        }
        if artifact_identity and "observed_main_sha256" in artifact_identity:
            artifact_value["observed_main_sha256"] = artifact_identity[
                "observed_main_sha256"
            ]
    return {
        "schema_version": RECEIPT_SCHEMA_VERSION,
        "adapter": "jev_visual_judge-v1",
        "mode": "shadow_advisory",
        "release_gate_eligible": False,
        "status": "inconclusive",
        "model": {"requested": MODEL_ID, "returned": None},
        "rubric": _rubric_identity(),
        "manifest": {
            "schema_version": manifest["schema_version"] if manifest else None,
            "sha256": manifest_sha256,
            "artifact": artifact_value,
        },
        "checkpoints": checkpoints,
        "usage": {
            "requests": 0,
            "request_bytes": 0,
            "response_bytes": 0,
            "input_tokens": None,
            "output_tokens": None,
            "wall_ms": 0.0,
            "request_details": [],
        },
        "raw_responses": [],
        "errors": [],
    }


def _set_terminal_outcomes(receipt: dict[str, Any], status: str, reason: str) -> None:
    for checkpoint in receipt["checkpoints"]:
        checkpoint["status"] = status
        for requirement in checkpoint["requirements"]:
            requirement["status"] = status
            requirement["reason"] = reason
            requirement["probability"] = None


def _aggregate_status(statuses: list[str]) -> str:
    if not statuses:
        return "blocked"
    for status in ("blocked", "unavailable", "fail", "inconclusive"):
        if status in statuses:
            return status
    return "pass"


def _resolve_image_path(image_path: str, base_directory: Path) -> Path:
    path = Path(image_path).expanduser()
    return path if path.is_absolute() else base_directory / path


def _image_scratch_roots() -> tuple[Path, ...]:
    roots: list[Path] = []
    configured_temp = os.environ.get("TMPDIR")
    if configured_temp:
        roots.append(Path(configured_temp).expanduser())
    hermes_home = Path(
        os.environ.get("HERMES_HOME", str(Path.home() / ".hermes"))
    ).expanduser()
    roots.append(hermes_home / "cache" / "scratch")
    if not roots:
        roots.append(Path(tempfile.gettempdir()))
    return tuple(roots)


def _record_request_usage(
    receipt: dict[str, Any],
    *,
    elapsed_ms: float,
    request_bytes: int,
    response_bytes: int,
    http_status: int | None,
    input_tokens: int | None = None,
    output_tokens: int | None = None,
) -> None:
    detail = {
        "batch_id": len(receipt["usage"]["request_details"]) + 1,
        "http_status": http_status,
        "request_bytes": request_bytes,
        "response_bytes": response_bytes,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "wall_ms": round(elapsed_ms, 3),
    }
    usage = receipt["usage"]
    usage["request_details"].append(detail)
    usage["requests"] += 1
    usage["request_bytes"] += request_bytes
    usage["response_bytes"] += response_bytes
    usage["wall_ms"] = round(usage["wall_ms"] + elapsed_ms, 3)
    if input_tokens is not None:
        usage["input_tokens"] = (usage["input_tokens"] or 0) + input_tokens
    if output_tokens is not None:
        usage["output_tokens"] = (usage["output_tokens"] or 0) + output_tokens


def _http_error(status_code: int, response_bytes: int) -> ServiceCallError:
    if status_code in {401, 403}:
        return ServiceCallError(
            "service_auth_rejected",
            f"TypeSafe rejected the configured credential (HTTP {status_code}).",
            status="blocked",
            http_status=status_code,
            response_bytes=response_bytes,
            blocked=True,
        )
    if status_code in {400, 413, 415, 422}:
        return ServiceCallError(
            "service_rejected_request",
            f"TypeSafe rejected the bounded request (HTTP {status_code}).",
            status="blocked",
            http_status=status_code,
            response_bytes=response_bytes,
            blocked=True,
        )
    category = "service_busy" if status_code in {429, 529} else "service_http_error"
    return ServiceCallError(
        category,
        f"TypeSafe request was unavailable (HTTP {status_code}).",
        status="unavailable",
        http_status=status_code,
        response_bytes=response_bytes,
    )


def _read_response_bounded(
    connection: http.client.HTTPSConnection,
    response: http.client.HTTPResponse,
    deadline: float,
) -> bytes:
    chunks: list[bytes] = []
    total = 0
    while total <= MAX_RESPONSE_BYTES:
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            raise socket.timeout
        if connection.sock is not None:
            connection.sock.settimeout(remaining)
        chunk = response.read1(min(64 * 1024, MAX_RESPONSE_BYTES + 1 - total))
        if not chunk:
            return b"".join(chunks)
        chunks.append(chunk)
        total += len(chunk)
    return b"".join(chunks)


def call_typesafe(
    request: MultipartRequest, credential: str, timeout_seconds: float
) -> tuple[bytes, int, float]:
    if (
        "\r" in credential
        or "\n" in credential
        or not credential.strip()
        or credential != credential.strip()
        or not credential.isascii()
    ):
        raise ServiceCallError(
            "invalid_credential_shape",
            "TYPESAFE_API_KEY is not a valid HTTP credential value.",
            status="blocked",
            blocked=True,
        )
    connection = http.client.HTTPSConnection(
        API_HOST,
        443,
        timeout=timeout_seconds,
        context=ssl.create_default_context(),
    )
    started = time.perf_counter()
    deadline = started + timeout_seconds
    try:
        connection.request(
            "POST",
            API_PATH,
            body=request.body,
            headers={
                "Authorization": f"Bearer {credential}",
                "Content-Type": request.content_type,
                IMAGE_HEADER: "true",
                "Content-Length": str(len(request.body)),
            },
        )
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            raise socket.timeout
        if connection.sock is not None:
            connection.sock.settimeout(remaining)
        response = connection.getresponse()
        raw = _read_response_bounded(connection, response, deadline)
        elapsed_ms = (time.perf_counter() - started) * 1000
        if len(raw) > MAX_RESPONSE_BYTES:
            raise ServiceCallError(
                "response_too_large",
                "TypeSafe response exceeds the local response bound.",
                status="unavailable",
                http_status=response.status,
                response_bytes=len(raw),
            )
        if response.status != 200:
            raise _http_error(response.status, len(raw))
        content_type = response.getheader("Content-Type", "")
        if content_type.split(";", 1)[0].strip().lower() != "application/json":
            raise ServiceCallError(
                "invalid_content_type",
                "TypeSafe returned a non-JSON response.",
                status="unavailable",
                http_status=response.status,
                response_bytes=len(raw),
            )
        return raw, response.status, elapsed_ms
    except ServiceCallError:
        raise
    except (socket.timeout, TimeoutError):
        elapsed_ms = (time.perf_counter() - started) * 1000
        raise ServiceCallError(
            "request_timeout",
            "The TypeSafe request exceeded its bounded timeout.",
            status="unavailable",
        ) from None
    except ssl.SSLError:
        raise ServiceCallError(
            "tls_error",
            "The TypeSafe TLS connection could not be verified.",
            status="unavailable",
        ) from None
    except (OSError, http.client.HTTPException):
        raise ServiceCallError(
            "connection_error",
            "The TypeSafe request could not be completed.",
            status="unavailable",
        ) from None
    finally:
        connection.close()


def locate_control(
    image_path: Path,
    image_sha256: str,
    label: str,
    artifact: dict[str, str],
    output_path: Path,
    timeout_seconds: float = 20,
    refine: bool = True,
) -> dict[str, Any]:
    _check_timeout(timeout_seconds)
    _validate_non_private_text(label, "control label")
    identity = verify_artifact(artifact, Path.cwd())
    if not identity["verified"]:
        raise ManifestError("application main executable hash does not match")
    image = prepare_image("control", image_path, image_sha256, _image_scratch_roots())
    if image.original_dimensions != image.upright_dimensions:
        raise ImageError("control targeting requires upright source pixels")
    if (
        min(image.upright_dimensions) * MAX_IMAGE_SIDE
        < max(image.upright_dimensions) * MIN_IMAGE_SIDE
    ):
        raise ImageError("control targeting does not accept padded images")
    reference = f"jev-image-{uuid.uuid4().hex}"
    payload = {
        "model": MODEL_ID,
        "state": {"screenshot": reference},
        "assets": {reference: {"type": "image", "part": "control_image"}},
        "questions": {
            "present": {
                "type": "noul",
                "instructions": f"Is a fully visible, readable, enabled control labelled {label!r} present in `screenshot`?",
            },
            "target": {
                "type": "box",
                "instructions": f"The clickable control labelled {label!r} in `screenshot`. Bound the control itself, not a caption mentioning it.",
            },
        },
    }
    request_json = canonical_json(payload)
    body, content_type = _multipart_body(request_json, [("control_image", image)])
    request = MultipartRequest(
        payload, body, content_type, {}, len(request_json) + len(image.data)
    )
    credential = os.environ.get("TYPESAFE_API_KEY", "")
    raw, http_status, elapsed_ms = call_typesafe(request, credential, timeout_seconds)
    if credential.encode("utf-8") in raw:
        raise ServiceProtocolError("response_contains_credential")
    response = parse_json_strict(raw)
    if type(response) is not dict or set(response) != {"model", "answers", "usage"}:
        raise ServiceProtocolError("invalid_response_shape")
    model = validate_model_identity(response["model"])
    answers = response["answers"]
    if type(answers) is not dict or set(answers) != {"present", "target"}:
        raise ServiceProtocolError("invalid_target_answers")
    present = answers["present"]
    if (
        type(present) is not dict
        or set(present) != {"type", "noul"}
        or present["type"] != "noul"
    ):
        raise ServiceProtocolError("invalid_noul_answer_shape")
    probability = validate_noul_probability(present["noul"])
    target = validate_box_answer(answers["target"])
    receipt = {
        "model": {"requested": MODEL_ID, "returned": model},
        "artifact": identity,
        "image": image.evidence(),
        "label": label,
        "presence_probability": probability,
        "target": target,
        "http_status": http_status,
        "wall_ms": elapsed_ms,
        "usage": response["usage"],
        "raw_response": response,
    }
    _write_receipt(output_path, receipt)
    if probability >= PASS_THRESHOLD and target["confidence"] < 0.82 and refine:
        width, height = image.original_dimensions
        edges = target["box"]
        focus_width = min(
            width,
            max(
                MIN_IMAGE_SIDE, math.ceil((edges["right"] - edges["left"]) * width * 2)
            ),
        )
        focus_height = min(
            height,
            max(
                MIN_IMAGE_SIDE, math.ceil((edges["bottom"] - edges["top"]) * height * 3)
            ),
        )
        left = max(
            0,
            min(
                width - focus_width,
                round((edges["left"] + edges["right"]) * width / 2 - focus_width / 2),
            ),
        )
        top = max(
            0,
            min(
                height - focus_height,
                round((edges["top"] + edges["bottom"]) * height / 2 - focus_height / 2),
            ),
        )
        focus_path = output_path.with_suffix(".focus.png")
        if _sha256_file(image_path) != image_sha256:
            raise ImageError("source image changed before target refinement")
        with Image.open(image_path) as source:
            source.crop((left, top, left + focus_width, top + focus_height)).save(
                focus_path, format="PNG"
            )
        focused = locate_control(
            focus_path,
            _sha256_file(focus_path),
            label,
            artifact,
            output_path.with_suffix(".focus.json"),
            timeout_seconds,
            refine=False,
        )
        focus_box = focused["box"]
        mapped = {
            "left": (left + focus_box["left"] * focus_width) / width,
            "right": (left + focus_box["right"] * focus_width) / width,
            "top": (top + focus_box["top"] * focus_height) / height,
            "bottom": (top + focus_box["bottom"] * focus_height) / height,
        }
        receipt["refinement"] = {
            "receipt": focused["receipt"],
            "source_pixel_region": [left, top, left + focus_width, top + focus_height],
            "mapped_box": mapped,
        }
        _write_receipt(output_path, receipt)
        return {
            **focused,
            "box": mapped,
            "bounds": [
                mapped["left"],
                1 - mapped["bottom"],
                mapped["right"] - mapped["left"],
                mapped["bottom"] - mapped["top"],
            ],
            "receipt": str(output_path),
        }
    if probability < PASS_THRESHOLD or target["confidence"] < 0.82:
        raise ServiceProtocolError("control_target_inconclusive")
    edges = target["box"]
    return {
        "model": model,
        "presence_probability": probability,
        "confidence": target["confidence"],
        "box": edges,
        "bounds": [
            edges["left"],
            1 - edges["bottom"],
            edges["right"] - edges["left"],
            edges["bottom"] - edges["top"],
        ],
        "receipt": str(output_path),
    }


def _empty_receipt() -> dict[str, Any]:
    return create_receipt()


def _add_error(
    receipt: dict[str, Any], category: str, message: str, http_status: int | None = None
) -> None:
    item: dict[str, Any] = {"category": category, "message": message}
    if http_status is not None:
        item["http_status"] = http_status
    receipt["errors"].append(item)


def _write_receipt(path: Path, receipt: dict[str, Any]) -> None:
    data = json.dumps(
        receipt,
        ensure_ascii=False,
        allow_nan=False,
        indent=2,
        sort_keys=True,
    ).encode("utf-8")
    if len(data) > MAX_RECEIPT_BYTES:
        raise OSError("receipt exceeds its local byte bound")
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_symlink():
        raise OSError("receipt target must not be a symbolic link")
    temporary_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb", dir=path.parent, prefix=f".{path.name}.", delete=False
        ) as stream:
            temporary_path = Path(stream.name)
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary_path, path)
    finally:
        if temporary_path is not None and temporary_path.exists():
            temporary_path.unlink()


def _read_manifest(path: Path) -> tuple[dict[str, Any], str, Path]:
    try:
        resolved_path = path.expanduser().resolve(strict=True)
        info = resolved_path.stat()
    except OSError as error:
        raise ManifestError("manifest file is unavailable") from error
    if not stat.S_ISREG(info.st_mode) or info.st_size <= 0:
        raise ManifestError("manifest must be a nonempty regular file")
    if info.st_size > MAX_MANIFEST_BYTES:
        raise ManifestError("manifest exceeds its byte bound")
    try:
        raw = resolved_path.read_bytes()
    except OSError as error:
        raise ManifestError("manifest file could not be read") from error
    digest = hashlib.sha256(raw).hexdigest()
    manifest = validate_manifest_data(parse_json_strict(raw))
    return manifest, digest, resolved_path.parent


def _apply_response(
    receipt: dict[str, Any],
    request: MultipartRequest,
    response: dict[str, Any],
) -> None:
    receipt["model"]["returned"] = response["model"]
    receipt["raw_responses"].append(
        {
            "sha256": response["raw_response_sha256"],
            "bytes": response["raw_response_bytes"],
            "json": response["raw_response"],
        }
    )
    probabilities = response["answers"]
    for checkpoint in receipt["checkpoints"]:
        for requirement in checkpoint["requirements"]:
            question_id = next(
                (
                    api_id
                    for api_id, target in request.question_map.items()
                    if target[0] == checkpoint["id"] and target[1] == requirement["id"]
                ),
                None,
            )
            probability = probabilities.get(question_id) if question_id else None
            status, reason = classify_noul(probability, requirement["expected"])
            requirement["probability"] = probability
            requirement["status"] = status
            requirement["reason"] = reason
        checkpoint["status"] = _aggregate_status(
            [requirement["status"] for requirement in checkpoint["requirements"]]
        )
    receipt["status"] = _aggregate_status(
        [checkpoint["status"] for checkpoint in receipt["checkpoints"]]
    )


def _check_timeout(value: float) -> None:
    if not math.isfinite(value) or not 0.1 <= value <= 120.0:
        raise ManifestError("timeout must be between 0.1 and 120 seconds")


def _output_conflicts(
    output_path: Path,
    manifest_path: Path,
    image_paths: list[Path],
    executable_path: Path,
) -> bool:
    try:
        resolved_output = output_path.resolve(strict=False)
        protected = [
            manifest_path.resolve(strict=True),
            executable_path.resolve(strict=True),
        ]
        protected.extend(image_path.resolve(strict=True) for image_path in image_paths)
    except OSError:
        return True
    return resolved_output in protected


def run_cli(
    manifest_argument: str, output_argument: str, timeout_seconds: float
) -> int:
    output_path = Path(output_argument).expanduser()
    receipt = _empty_receipt()
    try:
        if output_path.is_symlink() or (
            output_path.exists() and not output_path.is_file()
        ):
            raise ManifestError("receipt target must be a regular file")
        _check_timeout(timeout_seconds)
        manifest, manifest_digest, base_directory = _read_manifest(
            Path(manifest_argument)
        )
        receipt = create_receipt(manifest, manifest_digest)
        artifact_identity = verify_artifact(manifest["artifact"], base_directory)
        receipt = create_receipt(manifest, manifest_digest, artifact_identity)
        if not artifact_identity["verified"]:
            raise ManifestError("application main executable hash does not match")
        allowed_roots = _image_scratch_roots()
        prepared_images: list[PreparedImage] = []
        resolved_image_paths: list[Path] = []
        for checkpoint in manifest["checkpoints"]:
            image_path = _resolve_image_path(checkpoint["image_path"], base_directory)
            resolved_image_paths.append(image_path)
            prepared_images.append(
                prepare_image(
                    checkpoint["id"],
                    image_path,
                    checkpoint["image_sha256"],
                    allowed_roots,
                )
            )
        receipt = create_receipt(
            manifest, manifest_digest, artifact_identity, prepared_images
        )
        _, executable = resolve_main_executable(
            manifest["artifact"]["app_path"], base_directory
        )
        if _output_conflicts(
            output_path,
            Path(manifest_argument).expanduser(),
            resolved_image_paths,
            executable,
        ):
            raise ManifestError("receipt output conflicts with a protected input")
        request = build_request(manifest, prepared_images)
    except ManifestError:
        _add_error(
            receipt, "manifest_blocked", "Manifest or artifact validation failed."
        )
        receipt["status"] = "blocked"
        _set_terminal_outcomes(receipt, "blocked", "manifest_or_artifact_invalid")
        try:
            _write_receipt(output_path, receipt)
        except OSError:
            sys.stderr.write("Could not write the bounded Jev evidence receipt.\n")
        return 2
    except ImageError as error:
        _add_error(
            receipt,
            "image_blocked",
            f"Screenshot validation or preparation failed: {error}",
        )
        receipt["status"] = "blocked"
        _set_terminal_outcomes(receipt, "blocked", "image_invalid_or_unsafe")
        try:
            _write_receipt(output_path, receipt)
        except OSError:
            sys.stderr.write("Could not write the bounded Jev evidence receipt.\n")
        return 2
    except OSError:
        _add_error(receipt, "input_blocked", "A required local input is unavailable.")
        receipt["status"] = "blocked"
        _set_terminal_outcomes(receipt, "blocked", "local_input_unavailable")
        try:
            _write_receipt(output_path, receipt)
        except OSError:
            sys.stderr.write("Could not write the bounded Jev evidence receipt.\n")
        return 2

    credential = os.environ.get("TYPESAFE_API_KEY", "")
    if not credential.strip():
        _add_error(
            receipt,
            "credential_missing",
            "TYPESAFE_API_KEY is not set; inference was not attempted.",
        )
        receipt["status"] = "blocked"
        _set_terminal_outcomes(receipt, "blocked", "credential_missing")
        try:
            _write_receipt(output_path, receipt)
        except OSError:
            sys.stderr.write("Could not write the bounded Jev evidence receipt.\n")
            return 2
        return 2

    started = time.perf_counter()
    raw = b""
    try:
        raw, http_status, elapsed_ms = call_typesafe(
            request, credential, timeout_seconds
        )
        response = parse_service_response(
            raw, list(request.question_map), credential=credential
        )
        _record_request_usage(
            receipt,
            elapsed_ms=elapsed_ms,
            request_bytes=len(request.body),
            response_bytes=len(raw),
            http_status=http_status,
            input_tokens=response["usage"]["input_tokens"],
            output_tokens=response["usage"]["output_tokens"],
        )
        receipt["usage"]["request_details"][0]["expanded_bytes"] = (
            request.expanded_bytes
        )
        _apply_response(receipt, request, response)
    except ServiceCallError as error:
        if error.category != "invalid_credential_shape":
            elapsed_ms = (time.perf_counter() - started) * 1000
            _record_request_usage(
                receipt,
                elapsed_ms=elapsed_ms,
                request_bytes=len(request.body),
                response_bytes=error.response_bytes,
                http_status=error.http_status,
            )
            receipt["usage"]["request_details"][0]["expanded_bytes"] = (
                request.expanded_bytes
            )
        _add_error(receipt, error.category, error.message, error.http_status)
        receipt["status"] = error.status
        _set_terminal_outcomes(receipt, error.status, error.category)
    except ServiceProtocolError as error:
        elapsed_ms = (time.perf_counter() - started) * 1000
        _record_request_usage(
            receipt,
            elapsed_ms=elapsed_ms,
            request_bytes=len(request.body),
            response_bytes=len(raw),
            http_status=200,
        )
        receipt["usage"]["request_details"][0]["expanded_bytes"] = (
            request.expanded_bytes
        )
        _add_error(
            receipt,
            error.category,
            "TypeSafe returned an invalid or mismatched response.",
            200,
        )
        receipt["status"] = "unavailable"
        _set_terminal_outcomes(receipt, "unavailable", error.category)
    try:
        _write_receipt(output_path, receipt)
    except OSError:
        sys.stderr.write("Could not write the bounded Jev evidence receipt.\n")
        return 2
    return 0 if receipt["status"] in {"pass", "fail", "inconclusive"} else 3


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Developer-only advisory Jev visual judgment adapter"
    )
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--timeout-seconds", required=True, type=float)
    arguments = parser.parse_args(argv)
    return run_cli(arguments.manifest, arguments.output, arguments.timeout_seconds)


if __name__ == "__main__":
    raise SystemExit(main())
