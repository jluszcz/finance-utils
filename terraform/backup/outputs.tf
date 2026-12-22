output "role_arn" {
  description = "Role the AWS profile's `credential_process` line names."
  value       = aws_iam_role.backup.arn
}

output "profile_arn" {
  description = "Roles Anywhere profile the AWS profile's `credential_process` line names."
  value       = aws_rolesanywhere_profile.backup.arn
}

output "bucket" {
  description = "Bucket name, for `bucket` in the application's config.toml."
  value       = aws_s3_bucket.backup.bucket
}
