mock_provider "aws" {
  override_during = plan

  mock_data "aws_region" {
    defaults = {
      region = "us-east-2"
    }
  }

  mock_data "aws_caller_identity" {
    defaults = {
      account_id = "123456789012"
    }
  }

  mock_data "aws_iam_policy_document" {
    defaults = {
      json = "{}"
    }
  }

  mock_data "aws_ssm_parameter" {
    defaults = {
      insecure_value = "arn:aws:rolesanywhere:us-east-2:123456789012:trust-anchor/example"
    }
  }

  mock_resource "aws_s3_bucket" {
    defaults = {
      arn = "arn:aws:s3:::app-123456789012-us-east-2-an"
    }
  }

  mock_resource "aws_iam_role" {
    defaults = {
      arn = "arn:aws:iam::123456789012:role/app.backup"
    }
  }
}

variables {
  name = "app"
}

run "names_derive_from_the_application" {
  command = plan

  assert {
    condition     = aws_s3_bucket.backup.bucket == "app-123456789012-us-east-2-an"
    error_message = "a different bucket name replaces a live bucket"
  }

  assert {
    condition     = aws_iam_role.backup.name == "app.backup"
    error_message = "role name"
  }

  assert {
    condition     = aws_rolesanywhere_profile.backup.name == "app"
    error_message = "profile name"
  }
}

run "the_identity_may_only_add_objects" {
  command = plan

  assert {
    condition     = length(data.aws_iam_policy_document.backup.statement) == 1
    error_message = "the upload statement must be the only grant"
  }

  assert {
    condition     = data.aws_iam_policy_document.backup.statement[0].actions == toset(["s3:PutObject"])
    error_message = "PutObject only"
  }

  assert {
    condition     = data.aws_iam_policy_document.backup.statement[0].resources == toset(["arn:aws:s3:::app-123456789012-us-east-2-an/*"])
    error_message = "the whole of this application's bucket, and nothing outside it"
  }

  assert {
    condition = alltrue([
      for c in data.aws_iam_policy_document.backup.statement[0].condition :
      c.test == "Null" && c.variable == "s3:if-none-match" && c.values == tolist(["false"])
    ]) && length(data.aws_iam_policy_document.backup.statement[0].condition) == 1
    error_message = "a put without If-None-Match could replace a backup"
  }
}

run "only_the_backup_certificate_from_this_accounts_anchor_is_trusted" {
  command = plan

  assert {
    condition = (
      jsondecode(aws_iam_role.backup.assume_role_policy).Statement[0].Condition.ArnEquals["aws:SourceArn"]
      == "arn:aws:rolesanywhere:us-east-2:123456789012:trust-anchor/example"
    )
    error_message = "trust anchor"
  }

  assert {
    condition = (
      jsondecode(aws_iam_role.backup.assume_role_policy).Statement[0].Condition.StringEquals["aws:PrincipalTag/x509Subject/CN"]
      == "finance-backup"
    )
    error_message = "certificate common name"
  }
}

run "backups_stay_in_standard_by_default" {
  command = plan

  assert {
    condition     = [for r in aws_s3_bucket_lifecycle_configuration.backup.rule : r.id] == ["expire", "expire-noncurrent", "abort-mpu"]
    error_message = "lifecycle rules"
  }
}

run "infrequent_access_is_opt_in" {
  command = plan

  variables {
    transition_to_ia_days = 30
  }

  assert {
    condition     = [for r in aws_s3_bucket_lifecycle_configuration.backup.rule : r.id] == ["expire", "transition-ia", "expire-noncurrent", "abort-mpu"]
    error_message = "lifecycle rules"
  }

  assert {
    condition     = one(aws_s3_bucket_lifecycle_configuration.backup.rule[1].transition).days == 30
    error_message = "transition age"
  }
}

run "a_transition_s3_would_refuse_is_rejected" {
  command = plan

  variables {
    transition_to_ia_days = 7
  }

  expect_failures = [var.transition_to_ia_days]
}

run "a_name_that_cannot_begin_a_bucket_name_is_rejected" {
  command = plan

  variables {
    name = "My App"
  }

  expect_failures = [var.name]
}
