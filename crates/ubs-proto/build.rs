fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=proto");
    let descriptors = protox::compile(
        [
            "proto/ubs/worker/v1/gateway.proto",
            "proto/ubs/worker/v1/capability.proto",
            "proto/ubs/builder/v1/spec.proto",
            "proto/ubs/builder/v1/session.proto",
        ],
        ["proto"],
    )?;
    tonic_prost_build::configure()
        .build_transport(false)
        .skip_debug([
            ".ubs.worker.v1.AssignJob",
            ".ubs.worker.v1.LeaseRenewed",
            ".ubs.worker.v1.ResourceTelemetry",
            ".ubs.builder.v1.BuildSpec",
            ".ubs.builder.v1.Hello",
            ".ubs.builder.v1.Capabilities",
            ".ubs.builder.v1.Start",
            ".ubs.builder.v1.Log",
            ".ubs.builder.v1.File",
        ])
        .compile_fds(descriptors)?;
    Ok(())
}
