data "aws_caller_identity" "current" {}

data "aws_region" "current" {}

/**************************************
* Backup Bucket
**************************************/

# Composed from the caller's own account and region rather than chosen, which is
# what lets it be written in a public repository: a chosen name would say where
# the owner's finances are backed up, while this one is legible only to whoever
# already holds the profile.
resource "aws_s3_bucket" "backup" {
  bucket           = format("%s-%s-%s-an", var.name, data.aws_caller_identity.current.account_id, data.aws_region.current.region)
  bucket_namespace = "account-regional"
}

resource "aws_s3_bucket_public_access_block" "backup" {
  bucket = aws_s3_bucket.backup.id

  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

# The AWS-managed aws/s3 key, stated rather than left to the account default,
# because the IAM policy below leans on it: that key's own policy grants
# same-account principals use of it via kms:ViaService, so the backup identity
# needs no kms:GenerateDataKey grant. A customer-managed key would need one.
resource "aws_s3_bucket_server_side_encryption_configuration" "backup" {
  bucket = aws_s3_bucket.backup.id

  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "aws:kms"
    }
    bucket_key_enabled = true

    # Declared to match what S3 already enforces; left out, the provider
    # plans it away on every run.
    blocked_encryption_types = ["SSE-C"]
  }
}

# A whole-bucket resource, which is why each application has its own bucket.
resource "aws_s3_bucket_lifecycle_configuration" "backup" {
  bucket = aws_s3_bucket.backup.id

  rule {
    id     = "expire"
    status = "Enabled"

    filter {}

    expiration {
      days = 548
    }
  }

  dynamic "rule" {
    for_each = var.transition_to_ia_days[*]

    content {
      id     = "transition-ia"
      status = "Enabled"

      filter {}

      transition {
        days          = rule.value
        storage_class = "STANDARD_IA"
      }
    }
  }

  rule {
    id     = "expire-noncurrent"
    status = "Enabled"

    filter {}

    noncurrent_version_expiration {
      noncurrent_days = 30
    }
  }

  rule {
    id     = "abort-mpu"
    status = "Enabled"

    filter {}

    abort_incomplete_multipart_upload {
      days_after_initiation = 7
    }
  }
}

/**************************************
* Backup Role (IAM Roles Anywhere)
**************************************/

data "aws_iam_policy_document" "backup" {
  # PutObject and nothing else. Uploads run unattended, so the policy is what
  # bounds a stolen session: it can add objects, but cannot read, overwrite, or
  # delete a backup, or list the bucket. Restores run under the owner's own
  # identity.
  #
  # The whole bucket rather than a prefix: it holds nothing but backups, and a
  # prefix here would have to match `backup::Spec::key_for` with nothing tying
  # the two together but `AccessDenied`.
  statement {
    actions   = ["s3:PutObject"]
    resources = ["${aws_s3_bucket.backup.arn}/*"]

    # Only with `If-None-Match: *`, so a put can create a backup but never
    # replace one. Without it the bucket has no versioning to fall back on,
    # and an overwrite would destroy a backup as surely as a delete.
    condition {
      test     = "Null"
      variable = "s3:if-none-match"
      values   = ["false"]
    }
  }
}

# Assumed through IAM Roles Anywhere with the Mac's keychain certificate
# (dotfiles' roles-anywhere-cert), so the upload gets one-hour credentials and
# nothing long-lived exists to steal.

data "aws_ssm_parameter" "trust_anchor_arn" {
  # Published by the AmazonWebServices repo.
  name = "/roles-anywhere/trust-anchor-arn"
}

resource "aws_iam_role" "backup" {
  name = "${var.name}.backup"

  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect    = "Allow"
        Principal = { Service = "rolesanywhere.amazonaws.com" }
        Action    = ["sts:AssumeRole", "sts:TagSession", "sts:SetSourceIdentity"]
        Condition = {
          # Only this account's laptop anchor, and only the backup certificate
          # it issues: another certificate from the same CA gets nothing here.
          ArnEquals = {
            "aws:SourceArn" = data.aws_ssm_parameter.trust_anchor_arn.insecure_value
          }
          StringEquals = {
            "aws:PrincipalTag/x509Subject/CN" = "finance-backup"
          }
        }
      }
    ]
  })
}

resource "aws_iam_role_policy" "backup" {
  name   = "backup"
  role   = aws_iam_role.backup.name
  policy = data.aws_iam_policy_document.backup.json
}

resource "aws_rolesanywhere_profile" "backup" {
  name      = var.name
  enabled   = true
  role_arns = [aws_iam_role.backup.arn]
}
