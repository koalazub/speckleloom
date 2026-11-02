import hashlib
import json
import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
from io import BytesIO
from pathlib import Path

from PIL import Image

from tools import jev_visual_judge as judge

ROOT = Path(__file__).resolve().parent
MODULE_PATH = ROOT / "tools" / "jev_visual_judge.py"


class JevVisualJudgeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR"))
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.image_path = self.root / "synthetic-window.png"
        self.app_path = self.root / "synthetic-app-main"
        self.write_image(self.image_path, (640, 240))
        self.app_path.write_bytes(b"synthetic app executable for validation")
        self.manifest = self.make_manifest()

    def write_image(self, path, size=(640, 480), image_format="PNG"):
        Image.new("RGB", size, (32, 80, 120)).save(path, format=image_format)

    def make_manifest(self):
        return {
            "schema_version": 1,
            "artifact": {
                "app_path": str(self.app_path),
                "main_sha256": hashlib.sha256(self.app_path.read_bytes()).hexdigest(),
            },
            "checkpoints": [
                {
                    "id": "camera-light",
                    "scenario": "synthetic camera window",
                    "image_path": str(self.image_path),
                    "image_sha256": hashlib.sha256(
                        self.image_path.read_bytes()
                    ).hexdigest(),
                    "theme": "light",
                    "viewport": {"width": 640, "height": 480},
                    "requirements": [
                        {
                            "id": "demo-label",
                            "instructions": "Is the synthetic demo label visible?",
                            "type": "noul",
                            "expected": True,
                        }
                    ],
                    "state": {"synthetic_only": True, "window": "camera"},
                }
            ],
        }

    def prepare(self, manifest=None):
        value = manifest or self.manifest
        judge.validate_manifest_data(value)
        checkpoint = value["checkpoints"][0]
        image_path = Path(checkpoint["image_path"])
        return judge.prepare_image(
            checkpoint["id"],
            image_path,
            checkpoint["image_sha256"],
            self.root,
        )

    def test_manifest_shape_and_duplicate_ids_are_strict(self):
        self.assertIs(judge.validate_manifest_data(self.manifest), self.manifest)

        duplicate_checkpoint = json.loads(json.dumps(self.manifest))
        duplicate_checkpoint["checkpoints"].append(
            duplicate_checkpoint["checkpoints"][0]
        )
        with self.assertRaisesRegex(judge.ManifestError, "checkpoint identifiers"):
            judge.validate_manifest_data(duplicate_checkpoint)

        duplicate_requirement = json.loads(json.dumps(self.manifest))
        duplicate_requirement["checkpoints"][0]["requirements"].append(
            duplicate_requirement["checkpoints"][0]["requirements"][0]
        )
        with self.assertRaisesRegex(judge.ManifestError, "requirement identifiers"):
            judge.validate_manifest_data(duplicate_requirement)

    def test_manifest_rejects_unknown_shapes_private_state_and_box_only_questions(self):
        unknown = json.loads(json.dumps(self.manifest))
        unknown["unexpected"] = True
        with self.assertRaisesRegex(judge.ManifestError, "invalid shape"):
            judge.validate_manifest_data(unknown)

        unsafe_state = json.loads(json.dumps(self.manifest))
        unsafe_state["checkpoints"][0]["state"]["recording_path"] = "private"
        with self.assertRaisesRegex(judge.ManifestError, "sensitive field"):
            judge.validate_manifest_data(unsafe_state)

        no_synthetic_declaration = json.loads(json.dumps(self.manifest))
        no_synthetic_declaration["checkpoints"][0]["state"] = {"window": "camera"}
        with self.assertRaisesRegex(judge.ManifestError, "synthetic-only"):
            judge.validate_manifest_data(no_synthetic_declaration)

        box_only = json.loads(json.dumps(self.manifest))
        box_only["checkpoints"][0]["requirements"][0]["type"] = "box"
        with self.assertRaisesRegex(judge.ManifestError, "only Noul"):
            judge.validate_manifest_data(box_only)

    def test_json_parser_rejects_duplicate_keys_and_non_finite_numbers(self):
        with self.assertRaisesRegex(judge.ManifestError, "invalid or ambiguous"):
            judge.parse_json_strict(b'{"schema_version":1,"schema_version":1}')
        with self.assertRaisesRegex(judge.ManifestError, "invalid or ambiguous"):
            judge.parse_json_strict(b'{"value":NaN}')

    def test_image_preparation_preserves_hashes_and_pads_to_api_minimum(self):
        prepared = self.prepare()
        self.assertEqual((640, 240), prepared.original_dimensions)
        self.assertEqual((640, 240), prepared.upright_dimensions)
        self.assertEqual((640, 280), prepared.prepared_dimensions)
        self.assertEqual(
            hashlib.sha256(self.image_path.read_bytes()).hexdigest(),
            prepared.original_sha256,
        )
        self.assertEqual(
            hashlib.sha256(prepared.data).hexdigest(), prepared.prepared_sha256
        )
        with Image.open(BytesIO(prepared.data)) as image:
            self.assertEqual("PNG", image.format)

    def test_image_preparation_applies_exif_orientation_before_upload(self):
        oriented_path = self.root / "oriented.jpg"
        image = Image.new("RGB", (320, 400), (210, 30, 20))
        exif = Image.Exif()
        exif[274] = 6
        image.save(oriented_path, format="JPEG", exif=exif)
        prepared = judge.prepare_image(
            "oriented",
            oriented_path,
            hashlib.sha256(oriented_path.read_bytes()).hexdigest(),
            self.root,
        )
        self.assertEqual((320, 400), prepared.original_dimensions)
        self.assertEqual((400, 320), prepared.upright_dimensions)
        self.assertEqual((400, 320), prepared.prepared_dimensions)
        self.assertEqual("jpg", prepared.image_format)

    def test_image_hash_path_format_and_resource_limits_are_enforced(self):
        with self.assertRaisesRegex(judge.ImageError, "SHA-256"):
            judge.prepare_image("bad-hash", self.image_path, "0" * 64, self.root)

        outside = self.root.parent / f"{self.root.name}-outside.png"
        self.addCleanup(lambda: outside.unlink(missing_ok=True))
        self.write_image(outside)
        with self.assertRaisesRegex(judge.ImageError, "outside the test scratch"):
            judge.prepare_image(
                "outside",
                outside,
                hashlib.sha256(outside.read_bytes()).hexdigest(),
                self.root,
            )

        oversized = self.root / "oversized.png"
        with oversized.open("wb") as stream:
            stream.truncate(judge.MAX_IMAGE_BYTES + 1)
        with self.assertRaisesRegex(judge.ImageError, "per-image byte bound"):
            judge.prepare_image(
                "oversized",
                oversized,
                "0" * 64,
                self.root,
            )

        animated_path = self.root / "animated.gif"
        frames = [Image.new("RGB", (320, 280), color) for color in ("red", "blue")]
        frames[0].save(
            animated_path,
            format="GIF",
            save_all=True,
            append_images=frames[1:],
            duration=20,
            loop=0,
        )
        with self.assertRaisesRegex(judge.ImageError, "PNG or JPEG"):
            judge.prepare_image(
                "animated",
                animated_path,
                hashlib.sha256(animated_path.read_bytes()).hexdigest(),
                self.root,
            )

    def test_artifact_identity_verifies_a_bundle_main_executable(self):
        bundle = self.root / "Synthetic.app"
        executable = bundle / "Contents" / "MacOS" / "Synthetic"
        executable.parent.mkdir(parents=True)
        executable.write_bytes(b"synthetic bundle main executable")
        info = bundle / "Contents" / "Info.plist"
        with info.open("wb") as stream:
            plistlib.dump({"CFBundleExecutable": "Synthetic"}, stream)
        identity = judge.verify_artifact(
            {
                "app_path": str(bundle),
                "main_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
            },
            self.root,
        )
        self.assertTrue(identity["verified"])
        self.assertEqual(
            hashlib.sha256(executable.read_bytes()).hexdigest(), identity["main_sha256"]
        )
        mismatch = judge.verify_artifact(
            {"app_path": str(executable), "main_sha256": "0" * 64}, self.root
        )
        self.assertFalse(mismatch["verified"])
        self.assertEqual(
            hashlib.sha256(executable.read_bytes()).hexdigest(),
            mismatch["observed_main_sha256"],
        )

    def test_request_batches_questions_and_references_each_image_once(self):
        second_path = self.root / "synthetic-window-2.png"
        self.write_image(second_path, (400, 400))
        second_checkpoint = json.loads(json.dumps(self.manifest["checkpoints"][0]))
        second_checkpoint["id"] = "camera-dark"
        second_checkpoint["image_path"] = str(second_path)
        second_checkpoint["image_sha256"] = hashlib.sha256(
            second_path.read_bytes()
        ).hexdigest()
        second_checkpoint["theme"] = "dark"
        second_checkpoint["requirements"].append(
            {
                "id": "preview-control",
                "instructions": "Is a camera preview control visible?",
                "type": "noul",
                "expected": True,
            }
        )
        manifest = json.loads(json.dumps(self.manifest))
        manifest["checkpoints"].append(second_checkpoint)
        judge.validate_manifest_data(manifest)
        images = [
            self.prepare(),
            judge.prepare_image(
                "camera-dark",
                second_path,
                second_checkpoint["image_sha256"],
                self.root,
            ),
        ]
        request = judge.build_request(manifest, images)
        references = list(request.payload["assets"])
        self.assertEqual(2, len(references))
        self.assertEqual(3, len(request.payload["questions"]))
        for reference in references:
            self.assertEqual(
                1,
                judge._count_reference_in_json_values(
                    {
                        "state": request.payload["state"],
                        "questions": request.payload["questions"],
                    },
                    reference,
                ),
            )
        boundary = request.content_type.split("boundary=", 1)[1]
        self.assertTrue(request.body.startswith(f"--{boundary}\r\n".encode()))
        self.assertLess(
            request.body.find(b'name="request"'),
            request.body.find(b'name="image_000"'),
        )
        self.assertEqual(judge.MODEL_ID, request.payload["model"])
        self.assertLessEqual(request.expanded_bytes, judge.MAX_EXPANDED_BYTES)
        self.assertLessEqual(len(request.body), judge.MAX_REQUEST_BYTES)

    def test_model_answer_identity_and_missing_answers_are_explicit(self):
        self.assertEqual(judge.MODEL_ID, judge.validate_model_identity("jev-1.14.0"))
        for model in ("jev-latest", "jev-1.13.0", "jev-preview"):
            with self.subTest(model=model):
                with self.assertRaises(judge.ServiceProtocolError):
                    judge.validate_model_identity(model)
        self.assertEqual(["q1"], judge.validate_answer_identities(["q0", "q1"], ["q0"]))
        with self.assertRaisesRegex(
            judge.ServiceProtocolError, "unexpected_answer_question_id"
        ):
            judge.validate_answer_identities(["q0"], ["q-extra"])
        with self.assertRaisesRegex(
            judge.ServiceProtocolError, "duplicate_request_question_id"
        ):
            judge.validate_answer_identities(["q0", "q0"], ["q0"])

    def test_box_bounds_are_normalized_and_never_define_presence(self):
        validated = judge.validate_box_answer(
            {
                "type": "box",
                "box": {"top": 0.1, "bottom": 0.9, "left": 0.2, "right": 0.8},
                "confidence": 0.7,
            }
        )
        self.assertEqual(0.2, validated["box"]["left"])
        self.assertNotIn("present", validated)
        invalid_boxes = (
            {"top": -0.1, "bottom": 0.9, "left": 0.2, "right": 0.8},
            {"top": 0.8, "bottom": 0.2, "left": 0.2, "right": 0.8},
            {"top": 0.1, "bottom": 0.9, "left": 0.8, "right": 0.2},
        )
        for box in invalid_boxes:
            with self.subTest(box=box):
                with self.assertRaises(judge.ServiceProtocolError):
                    judge.validate_box_answer(
                        {"type": "box", "box": box, "confidence": 0.5}
                    )

    def test_uncertainty_never_becomes_a_pass(self):
        self.assertEqual(
            ("pass", "probability_meets_expected_true_threshold"),
            judge.classify_noul(0.8, True),
        )
        self.assertEqual(
            ("fail", "probability_meets_expected_true_failure_threshold"),
            judge.classify_noul(0.2, True),
        )
        self.assertEqual(
            ("inconclusive", "probability_is_uncertain"), judge.classify_noul(0.5, True)
        )
        self.assertEqual(
            ("pass", "probability_meets_expected_false_threshold"),
            judge.classify_noul(0.2, False),
        )
        self.assertEqual(
            ("inconclusive", "missing_answer"), judge.classify_noul(None, True)
        )

    def test_invalid_provider_json_shape_is_rejected_without_fabricated_success(self):
        with self.assertRaisesRegex(
            judge.ServiceProtocolError, "invalid_response_shape"
        ):
            judge.parse_service_response(b"{}", ["q0000"])
        with self.assertRaisesRegex(
            judge.ServiceProtocolError, "invalid_response_json"
        ):
            judge.parse_service_response(b'{"model":"jev-1.14.0",', ["q0000"])

    def test_receipt_is_machine_readable_and_advisory_only(self):
        receipt = judge.create_receipt(
            self.manifest,
            hashlib.sha256(b"manifest").hexdigest(),
        )
        self.assertEqual(1, receipt["schema_version"])
        self.assertEqual("shadow_advisory", receipt["mode"])
        self.assertFalse(receipt["release_gate_eligible"])
        self.assertEqual(judge.MODEL_ID, receipt["model"]["requested"])
        self.assertEqual(1, len(receipt["checkpoints"]))
        self.assertEqual("pending", receipt["checkpoints"][0]["status"])
        self.assertNotIn("credential", json.dumps(receipt).lower())

    def test_missing_credential_subprocess_writes_blocked_receipt_without_request(self):
        manifest_path = self.root / "manifest.json"
        output_path = self.root / "receipt.json"
        manifest_path.write_text(json.dumps(self.manifest), encoding="utf-8")
        environment = os.environ.copy()
        environment.pop("TYPESAFE_API_KEY", None)
        completed = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                str(MODULE_PATH),
                "--manifest",
                str(manifest_path),
                "--output",
                str(output_path),
                "--timeout-seconds",
                "5",
            ],
            env=environment,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(2, completed.returncode)
        self.assertEqual("", completed.stdout)
        receipt = json.loads(output_path.read_text(encoding="utf-8"))
        self.assertEqual("blocked", receipt["status"])
        self.assertEqual(0, receipt["usage"]["requests"])
        self.assertEqual([], receipt["raw_responses"])
        self.assertEqual("credential_missing", receipt["errors"][0]["category"])
        self.assertEqual(
            "blocked", receipt["checkpoints"][0]["requirements"][0]["status"]
        )
        self.assertNotIn("TYPESAFE_API_KEY", receipt)
        self.assertNotIn("Authorization", completed.stderr)


if __name__ == "__main__":
    unittest.main()
