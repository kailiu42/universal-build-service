"""Check that the controller's credentials and the build boundary stay separate."""

import sys

import yaml


def load(path):
    with open(path, encoding="utf-8") as rendered:
        return {
            (doc["kind"], doc["metadata"]["name"]): doc
            for doc in yaml.safe_load_all(rendered)
            if doc
        }


def check(rendered, native_runtime):
    name = "check-pod-worker"
    sandbox = "ubs-scratch-builds"
    deployment = rendered["Deployment", name]
    pod = deployment["spec"]["template"]["spec"]
    container, = pod["containers"]
    data = rendered["ConfigMap", f"{name}-config"]["data"]
    config = yaml.safe_load(data["pod-worker.yaml"])
    package = config["workloads"]["package"]
    profile = yaml.safe_load(data["package.yaml"])
    kube = config["provider"]["kubernetes"]

    assert deployment["metadata"].get("namespace", "ubs") == "ubs"
    assert deployment["spec"]["replicas"] == 1 and deployment["spec"]["strategy"] == {"type": "Recreate"}
    assert pod["serviceAccountName"] == name and not pod["automountServiceAccountToken"]
    assert container["securityContext"]["capabilities"] == {"drop": ["ALL"]}
    assert container["securityContext"]["readOnlyRootFilesystem"]
    kata = native_runtime == "ubs-scratch-kata"
    assert "@sha256:" in container["image"] and "image" not in kube
    assert package["profile"] == "/etc/ubs/profiles/package.yaml"
    expected_formats = {"rpm", "apk"} if kata else {"rpm", "deb", "arch", "apk"}
    assert set(package["formats"]) == expected_formats
    assert profile == {"version": 1, **{fmt: {"image": container["image"]} for fmt in expected_formats}}
    assert "kubernetes" not in config and "vm_type" not in config["build"]
    assert config["provider"]["kind"] == "kubernetes" and config["worker"]["id"] == kube["owner"]
    assert kube["namespace"] == sandbox and kube["mode"] == ("kata" if kata else "userns")
    assert kube.get("runtime_class") == (native_runtime if kata else None)
    assert config["capacity"] == {
        "cpu_millis": 4000, "memory": "1073741824B" if kata else "8GiB", "disk": "64GiB",
    }
    assert kube["disk_overhead"] == ("4194304KiB" if kata else "4GiB")
    assert "disk_overhead_mib" not in kube
    assert kube.get("apparmor_profile") == (
        None if native_runtime == "ubs-scratch-kata" else "ubs-pod-build"
    )

    volumes = {volume["name"]: volume for volume in pod["volumes"]}
    assert volumes["config"]["configMap"]["defaultMode"] == 0o444
    assert {
        "name": "config", "mountPath": package["profile"], "subPath": "package.yaml", "readOnly": True,
    } in container["volumeMounts"]
    assert volumes["workspace"]["persistentVolumeClaim"]["claimName"] == name
    assert rendered["PersistentVolumeClaim", name]["spec"]["accessModes"] == ["ReadWriteOnce"]
    projection = next(source["serviceAccountToken"] for source in volumes["kube-api"]["projected"]["sources"]
                      if "serviceAccountToken" in source)
    assert projection["path"] == "token" and projection["expirationSeconds"] == 3600
    assert volumes["oidc"]["secret"]["defaultMode"] == 0o600
    native = kube["volume"]
    assert "runtime" not in native and "native" not in kube
    assert native["memory_bytes"] == native["input_bytes"] == native["output_bytes"] == native["preflight_bytes"] == 1073741824
    assert native["ca"] == "/etc/ubs/secrets/scratch/ca.crt"
    assert native["identity"] == "/etc/ubs/secrets/scratch/identity.pem"
    assert native["geometry"]["1073741824"]["length"] == 1140850688
    assert volumes["scratch-broker"]["secret"] == {
        "secretName": "ci-scratch-client",
        "defaultMode": 0o600,
        "items": [{"key": key, "path": key} for key in ("ca.crt", "identity.pem")],
    }
    assert {
        "name": "scratch-broker", "mountPath": "/etc/ubs/secrets/scratch", "readOnly": True,
    } in container["volumeMounts"]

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
    }, {
        "apiGroups": ["node.k8s.io"], "resources": ["runtimeclasses"],
        "resourceNames": [native_runtime], "verbs": ["get"],
    }, {
        "apiGroups": [""], "resources": ["nodes"],
        "resourceNames": ["ci-scratch-node"], "verbs": ["get"],
    }, {
        "apiGroups": ["admissionregistration.k8s.io"], "resources": ["validatingwebhookconfigurations"],
        "resourceNames": ["ubs-scratch-native"], "verbs": ["get"],
    }]
    assert rendered["ClusterRole", f"ubs-build-{sandbox}"]["rules"] == expected_cluster_rules

    assert ("Namespace", sandbox) not in rendered
    assert not any(doc.get("metadata", {}).get("namespace") == sandbox
                   for (kind, _), doc in rendered.items() if kind == "NetworkPolicy")
    assert ("ValidatingWebhookConfiguration", "ubs-scratch-native") not in rendered
    for subject, expected in {
        "job": ["jobs"], "pod": ["pods", "pods/ephemeralcontainers", "pods/resize"],
        "input": ["configmaps"], "ticket": ["secrets"],
        "access": ["pods/exec", "pods/attach", "pods/portforward"],
    }.items():
        policy_name = f"ubs-build-{sandbox}-{subject}"
        policy = rendered["ValidatingAdmissionPolicy", policy_name]
        policy_binding = rendered["ValidatingAdmissionPolicyBinding", policy_name]
        assert policy["spec"]["failurePolicy"] == "Fail"
        rule, = policy["spec"]["matchConstraints"]["resourceRules"]
        assert rule["resources"] == expected
        if subject in {"job", "pod"}:
            policy_spec = policy["spec"]
            assert "matchConditions" not in policy_spec
            validations = [entry["expression"] for entry in policy_spec["validations"]]
            assert not any("emptyDir" in expression for expression in validations)
            volume_rule, = (expression for expression in validations if "reservationID" in expression)
            assert "size(variables.pod.volumes) == (variables.preflight ? 3 : 5)" in volume_rule
            assert volume_rule.count("csi.driver == 'scratch.ubs.build'") == 3
            assert all(f"volumeAttributes['role'] == \"{role}\"" in volume_rule for role in "DIA")
            affinity_rule, = (expression for expression in validations if "nodeSelectorTerms" in expression)
            assert 'f.operator == \'In\'' in affinity_rule and 'f.values == ["ci-scratch-node"]' in affinity_rule
            assert f'runtimeClassName == "{native_runtime}"' in affinity_rule
            build = next(expression for expression in validations if "variables.build].all" in expression)
            assert "(variables.preflight ? 'preflight' : 'build')" in build
            assert sum('quantity("4096Mi")' in expression for expression in validations) == 3
            assert ".items" not in build and 'm.name == "ticket"' not in build
            assert 'm.mountPath == "/work"' in build and 'm.mountPath == "/output"' in build
            assert ("variables.preflight ?" in build.split("size(c.volumeMounts)", 1)[1]) == (
                native_runtime == "ubs-scratch-userns"
            )
            assert sum("UBS_POD_ENGINE" in expression for expression in validations) == 3
        if subject == "access":
            assert rule["operations"] == ["CONNECT"] and rule["apiGroups"] == [""] and rule["scope"] == "Namespaced"
            validation, = policy["spec"]["validations"]
            assert validation["expression"] == "false"
        assert policy_binding["spec"] == {
            "policyName": policy_name, "validationActions": ["Deny"],
            "matchResources": {"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": sandbox}}},
        }


if __name__ == "__main__":
    default, userns, kata = sys.argv[1:]
    assert all("pod-worker" not in name and not name.startswith("ubs-build-") for _, name in load(default))
    check(load(userns), "ubs-scratch-userns")
    check(load(kata), "ubs-scratch-kata")
