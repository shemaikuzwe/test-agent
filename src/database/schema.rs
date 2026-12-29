// @generated automatically by Diesel CLI.

diesel::table! {
    jobs (deployment_id) {
        deployment_id -> Text,
        state -> Text,
        error -> Nullable<Text>,
        updated_at -> BigInt,
        created_at -> BigInt,
        image -> Text,
        application_id -> Text,
        port -> Nullable<Integer>,
        hostname -> Nullable<Text>,
        env -> Nullable<Text>,
        volume_path -> Nullable<Text>,
        service_name -> Nullable<Text>,
        memory_mb -> Nullable<Integer>,
        replicas -> Nullable<Integer>,
        health_path -> Nullable<Text>,
        memory_limit_mb -> Nullable<Integer>,
        node -> Nullable<Text>,
    }
}
