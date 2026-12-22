terraform {
  required_version = ">= 1.10"

  required_providers {
    aws = {
      source = "hashicorp/aws"
      # The floor for `bucket_namespace` and `blocked_encryption_types`.
      version = ">= 6.37"
    }
  }
}
