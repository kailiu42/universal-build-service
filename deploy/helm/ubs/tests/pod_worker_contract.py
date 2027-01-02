"""Check that the controller's credentials and the build boundary stay separate."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile

import yaml


def load(path):
    with open(path, encoding="utf-8") as rendered:
        return {
            (doc["kind"], doc["metadata"]["name"]): doc
            for doc in yaml.safe_load_all(rendered)
            if doc
        }


def validate_worker_config(worker, config):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        # Replace only host-local paths; preserve the rendered configuration contract.
        secret = root / "client-secret"
        secret.write_text("ci-placeholder\n", encoding="utf-8")
        secret.chmod(0o600)
        config["oidc"]["client_secret_file"] = str(secret)
        config["build"]["root_dir"] = str(root / "build")
        config["cache"]["dir"] = str(root / "cache")
        # The ConfigMap mount does not exist on the CI host. Supply a real
        # test certificate at a temporary path for the CLI's TLS validation.
        ca_fields = [
            (config[section], "ca_file")
            for section in ("gateway", "oidc", "storage")
            if "ca_file" in config[section]
        ]
        yocto = config["workloads"].get("yocto", {})
        if "cachestore_ca_file" in yocto:
            ca_fields.append((yocto, "cachestore_ca_file"))
        if ca_fields:
            ca = root / "ca.crt"
            subprocess.run([
                "openssl", "req", "-x509", "-newkey", "ec",
                "-pkeyopt", "ec_paramgen_curve:prime256v1", "-noenc",
                "-subj", "/CN=UBS Pod worker test CA", "-days", "1",
                "-keyout", root / "ca.key", "-out", ca,
            ], check=True, capture_output=True)
            for section, field in ca_fields:
                assert section[field] == "/etc/ubs/ca/ca.crt"
                section[field] = str(ca)
        path = root / "pod-worker.yaml"
        path.write_text(yaml.safe_dump(config), encoding="utf-8")
        subprocess.run([worker, "config", "validate", "--config", path], check=True)


def check(rendered, sandbox, runtime_class=None, yocto=False, ca=False):
    name = "check-pod-worker"
    kata = runtime_class is not None
    deployment = rendered["Deployment", name]
    pod = deployment["spec"]["template"]["spec"]
    container, = pod["containers"]
    data = rendered["ConfigMap", f"{name}-config"]["data"]
    assert data.keys() == {"pod-worker.yaml"}
    config = yaml.safe_load(data["pod-worker.yaml"])
    kube = config["provider"]["kubernetes"]

    assert deployment["metadata"].get("namespace", "ubs") == "ubs"
    assert deployment["spec"]["replicas"] == 1 and deployment["spec"]["strategy"] == {"type": "Recreate"}
    assert pod["serviceAccountName"] == name and not pod["automountServiceAccountToken"]
    assert container["securityContext"]["capabilities"] == {"drop": ["ALL"]}
    assert container["securityContext"]["readOnlyRootFilesystem"]
    assert "@sha256:" in container["image"]
    if yocto:
        assert config["workloads"].keys() == {"yocto"}
        settings = config["workloads"]["yocto"]
        expected_settings = {
            "workspace_dir": "/var/lib/ubs-worker/yocto-work",
            "cache_dir": "/var/lib/ubs-worker/yocto-cache",
            "trusted_origins": ["https://storage-build.example.test"],
            "cachestore_url": "https://storage-build.example.test:443/",
            "executors": {"scarthgap": {
                "image": "registry.example.test/ubs/yocto-executor@sha256:" + "fedcba9876543210" * 4,
            }},
        }
        if ca:
            expected_settings["cachestore_ca_file"] = "/etc/ubs/ca/ca.crt"
        assert settings == expected_settings
        assert kube["worker_image"] == container["image"]
    else:
        assert config["workloads"].keys() == {"package"}
        package = config["workloads"]["package"]
        expected_formats = {"rpm", "apk"} if kata else {"rpm", "deb", "arch", "apk"}
        assert set(package["formats"]) == expected_formats
        assert package["images"] == dict.fromkeys(expected_formats, container["image"])
    assert "kubernetes" not in config and "vm_type" not in config["build"]
    assert config["provider"]["kind"] == "kubernetes" and config["worker"]["id"] == kube["owner"]
    assert kube["namespace"] == sandbox and "mode" not in kube
    assert kube.get("runtime_class") == runtime_class
    assert config["capacity"] == {
        "cpu_millis": 4000, "memory": "1073741824B" if kata else "8GiB", "disk": "64GiB",
    }
    assert kube["disk_overhead"] == ("4194304KiB" if kata else "4GiB")
    assert kube["input_budget"] == "1GiB"
    assert kube["output_budget"] == ("2GiB" if kata else "1GiB")
    assert kube.get("apparmor_profile") == (None if kata else "ubs-pod-build")
    expected_keys = {
        "namespace", "owner", "storage_ip", "storage_hostname", "node_selector",
        "disk_overhead", "input_budget", "output_budget", "runtime_class" if kata else "apparmor_profile",
    }
    assert kube.keys() == expected_keys | ({"worker_image"} if yocto else set())

    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes.keys() == {"config", "workspace", "kube-api", "oidc"} | ({"trusted-ca"} if ca else set())
    if ca:
        assert volumes["trusted-ca"]["configMap"]["name"] == "ci-public-ca"
        assert {"name": "trusted-ca", "mountPath": "/etc/ubs/ca", "readOnly": True} in container["volumeMounts"]
    assert volumes["config"]["configMap"]["defaultMode"] == 0o444
    assert [mount for mount in container["volumeMounts"] if mount["name"] == "config"] == [{
        "name": "config", "mountPath": "/etc/ubs/pod-worker.yaml", "subPath": "pod-worker.yaml", "readOnly": True,
    }]
    assert volumes["workspace"]["persistentVolumeClaim"]["claimName"] == name
    assert rendered["PersistentVolumeClaim", name]["spec"]["accessModes"] == ["ReadWriteOnce"]
    projection = next(source["serviceAccountToken"] for source in volumes["kube-api"]["projected"]["sources"]
                      if "serviceAccountToken" in source)
    assert projection["path"] == "token" and projection["expirationSeconds"] == 3600
    assert volumes["oidc"]["secret"]["defaultMode"] == 0o600

    role = rendered["Role", name]
    binding = rendered["RoleBinding", name]
    assert role["metadata"]["namespace"] == binding["metadata"]["namespace"] == sandbox
    assert binding["subjects"] == [{"kind": "ServiceAccount", "name": name, "namespace": "ubs"}]
    permissions = {resource: set() for rule in role["rules"] for resource in rule["resources"]}
    for rule in role["rules"]:
        for resource in rule["resources"]:
            permissions[resource].update(rule["verbs"])
    assert permissions == {
        "jobs": {"create", "get", "list", "delete"},
        "pods": {"get", "list"},
        "pods/log": {"get"},
        "configmaps": {"create", "get", "list", "delete"},
        "secrets": {"create", "get", "list", "delete", "patch"},
        "networkpolicies": {"get"},
    }
    assert next(rule["resourceNames"] for rule in role["rules"] if rule["resources"] == ["networkpolicies"]) == [sandbox]
    expected_cluster_rules = [{
        "apiGroups": ["admissionregistration.k8s.io"],
        "resources": ["validatingadmissionpolicies", "validatingadmissionpolicybindings"],
        "resourceNames": [f"ubs-build-{sandbox}-{kind}" for kind in ("job", "pod", "input", "ticket", "access")],
        "verbs": ["get"],
    }]
    if kata:
        expected_cluster_rules.append({
            "apiGroups": ["node.k8s.io"], "resources": ["runtimeclasses"],
            "resourceNames": [runtime_class], "verbs": ["get"],
        })
    assert rendered["ClusterRole", f"ubs-build-{sandbox}"]["rules"] == expected_cluster_rules

    assert ("Namespace", sandbox) not in rendered
    network, = (doc for (kind, _), doc in rendered.items() if kind == "NetworkPolicy"
                and doc["metadata"].get("namespace") == sandbox)
    assert network["metadata"]["name"] == sandbox
    assert network["spec"] == {
        "podSelector": {},
        "policyTypes": ["Ingress", "Egress"],
        "egress": [{
            "to": [{"ipBlock": {"cidr": f'{kube["storage_ip"]}/32'}}],
            "ports": [{"protocol": "TCP", "port": 443}],
        }],
    }
    for subject, expected in {
        "job": ["jobs"], "pod": ["pods", "pods/ephemeralcontainers", "pods/resize"],
        "input": ["configmaps"], "ticket": ["secrets"],
        "access": ["pods/exec", "pods/attach", "pods/portforward", "pods/proxy"],
    }.items():
        policy_name = f"ubs-build-{sandbox}-{subject}"
        policy = rendered["ValidatingAdmissionPolicy", policy_name]["spec"]
        policy_binding = rendered["ValidatingAdmissionPolicyBinding", policy_name]["spec"]
        assert policy["failurePolicy"] == "Fail"
        rule, = policy["matchConstraints"]["resourceRules"]
        assert rule["resources"] == expected
        if subject in {"job", "pod"}:
            assert "matchConditions" not in policy
            validations = [entry["expression"] for entry in policy["validations"]]
            volume_rule, = (expression for expression in validations if "v.emptyDir.sizeLimit" in expression)
            assert "v.emptyDir.medium == ''" in volume_rule and "v.emptyDir.sizeLimit" in volume_rule
            assert all(check in volume_rule for check in (
                "v.configMap.name == variables.jobName",
                "v.secret.secretName == variables.jobName",
                "p.configMap.name == variables.jobName",
                "p.secret.name == variables.jobName",
            ))
            identity_rule, = (expression for expression in validations if "batch.kubernetes.io/controller-uid" in expression)
            assert "== variables.jobUID" in identity_rule
            mode_rule, = (expression for expression in validations if "variables.pod.runtimeClassName" in expression)
            if kata:
                assert f'runtimeClassName == "{runtime_class}"' in mode_rule
                assert "!has(variables.pod.hostUsers) || variables.pod.hostUsers" in mode_rule
            else:
                assert "!has(variables.pod.runtimeClassName)" in mode_rule
                assert "has(variables.pod.hostUsers) && !variables.pod.hostUsers" in mode_rule
            container_rule, = (expression for expression in validations if "c.securityContext.procMount" in expression)
            assert ("c.securityContext.procMount == 'Unmasked'" in container_rule) != kata
            assert "c.securityContext.capabilities.drop == ['ALL']" in container_rule
            if yocto:
                check_yocto_admission(policy, container["image"], settings["executors"]["scarthgap"]["image"])
            else:
                assert not any(container["image"] in expression for expression in validations)
                assert any("!has(variables.pod.securityContext.fsGroup)" in expression for expression in validations)
        if subject == "access":
            assert rule["operations"] == ["CONNECT"] and rule["apiGroups"] == [""] and rule["scope"] == "Namespaced"
            validation, = policy["validations"]
            assert validation["expression"] == "false"
        assert policy_binding == {
            "policyName": policy_name, "validationActions": ["Deny"],
            "matchResources": {"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": sandbox}}},
        }

    if worker := os.environ.get("UBS_WORKER_BIN"):
        validate_worker_config(worker, config)


def check_yocto_admission(policy, worker_image, executor_image):
    rules = [" ".join(entry["expression"].split()) for entry in policy["validations"]]
    assert any("variables.pod.securityContext.fsGroup == 1000" in rule for rule in rules)
    assert any("variables.fetch.name == 'fetch' && variables.build.name == 'build'" in rule for rule in rules)
    for phase in ("fetch", "transfer"):
        assert any(f'variables.{phase}.image == "{worker_image}"' in rule for rule in rules)
    assert any(f'variables.build.image == "{executor_image}"' in rule and "runAsNonRoot" in rule for rule in rules)
    for phase in ("fetch", "build", "transfer"):
        mount_rule, = (rule for rule in rules if f"variables.{phase}.volumeMounts.all" in rule)
        expected = {
            "build": {
                "/ubs/bitbake": True, "/ubs/layers": True, "/ubs/downloads": True, "/ubs/sstate-mirror": True,
                "/ubs/work": False, "/tmp": False,
            },
            "fetch": {
                "/ubs/bitbake": False, "/ubs/layers": False, "/ubs/downloads": False, "/ubs/sstate-mirror": False,
                "/ubs/work": False, "/output": False, "/job": True, "/ticket": True,
            },
            "transfer": {"/ubs/work": True, "/output": False, "/job": True, "/ticket": True},
        }[phase]
        assert f"size(variables.{phase}.volumeMounts) == {len(expected)}" in mount_rule
        for path, read_only in expected.items():
            mode = "m.readOnly)" if read_only else "(!has(m.readOnly) || !m.readOnly))"
            assert f'm.mountPath == "{path}" && {mode}' in mount_rule
        assert ('"/job"' in mount_rule) == ('"/ticket"' in mount_rule) == (phase != "build")


def check_standalone_example(path):
    name = "check-pod-worker"
    sandbox = "ubs-builds"
    cluster_name = f"ubs-build-{sandbox}"
    expected = {
        ("Deployment", name),
        ("ConfigMap", f"{name}-config"),
        ("PersistentVolumeClaim", name),
        ("ServiceAccount", name),
        ("Role", name),
        ("RoleBinding", name),
        ("ClusterRole", cluster_name),
        ("ClusterRoleBinding", cluster_name),
        ("NetworkPolicy", "check-default-deny"),
        ("NetworkPolicy", sandbox),
    } | {
        (kind, f"{cluster_name}-{scope}")
        for kind in ("ValidatingAdmissionPolicy", "ValidatingAdmissionPolicyBinding")
        for scope in ("job", "pod", "input", "ticket", "access")
    }
    actual = load(path).keys()
    assert actual == expected, (
        f"{path}: missing resources: {sorted(expected - actual)}; "
        f"unexpected resources: {sorted(actual - expected)}"
    )


if __name__ == "__main__":
    default, userns, kata, yocto_userns, yocto_kata, example_userns, example_kata = sys.argv[1:]
    assert all("pod-worker" not in name and not name.startswith("ubs-build-") for _, name in load(default))
    check(load(userns), "ubs-builds")
    check(load(kata), "ci-kata-builds", "ci-build-vm")
    check(load(yocto_userns), "ci-yocto-builds", yocto=True)
    check(load(yocto_kata), "ci-kata-builds", "ci-build-vm", yocto=True, ca=True)
    check_standalone_example(example_userns)
    check_standalone_example(example_kata)
